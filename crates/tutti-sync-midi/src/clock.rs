use crate::MIDI_CLOCK_TICKS;
use tutti_midi1::U14;
use tutti_midi1::system::{Common, Message, RealTime};
use tutti_midi1::transport::{Event, Follower};
use tutti_sync::arrayvec::ArrayVec;
use tutti_sync::tutti_units::{Beat, Bpm};
use tutti_sync::{Position, Reading, SourceEvent, TickCounts, TickState, Ticks};
use tutti_ump::Instant;

/// Timing Clocks to a quarter note.
const CLOCKS: f64 = Message::TIMING_CLOCKS_PER_QUARTER_NOTE as f64;

/// The events of one message, in order: at most three, a loss, a stop and a locate.
pub type ClockEvents = ArrayVec<SourceEvent, 3>;

/// What a [`ClockReader`] has counted since it was made: messages lost, late or out of place.
///
/// See [`ClockReader::receive`] for an example.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ClockCounts {
    /// What its [`Ticks`] counted of the Timing Clocks.
    pub ticks: TickCounts,
    /// Song Position Pointers that arrived while the source played, and were not acted on.
    pub ignored_pointers: u64,
}

/// Reads the MIDI Clock of a device, such as a drum machine.
///
/// Give it each System message of the input with the time it arrived, and pass the
/// [`SourceEvent`]s it returns to a [`Follower`](tutti_sync::Follower). Call
/// [`on_timeout`](Self::on_timeout) at [`deadline`](Self::deadline) to notice a source that has
/// gone silent.
///
/// Beats are quarter notes, counted from the source's Start. A Timing Clock is a 24th of one.
///
/// # Examples
///
/// ```
/// use tutti_sync_midi::ClockReader;
/// use tutti_sync_midi::tutti_midi1::system::{Message, RealTime};
/// use tutti_sync_midi::tutti_sync::{Position, SourceEvent};
/// use tutti_sync_midi::tutti_ump::Instant;
/// use tutti_sync_midi::tutti_sync::tutti_units::Beat;
///
/// let mut reader = ClockReader::new();
/// let at = Instant::from_micros(1_000);
/// assert!(reader.receive(Message::RealTime(RealTime::Start), at).is_empty());
///
/// // The first clock is where the source starts.
/// let events = reader.receive(Message::RealTime(RealTime::TimingClock), at);
/// assert_eq!(events[0], SourceEvent::Start { at, position: Position::Song(Beat::ZERO) });
/// ```
///
/// # Silence
///
/// A silence is measured as [`Ticks`] does it. While playing it gives [`SourceEvent::Lost`]. The
/// source still counts as playing, and when its clocks return the silence is counted as clocks of
/// the last period.
///
/// After a silence, a source may have stopped without being heard to. A Start is then taken. A
/// Continue or a Song Position Pointer says that it did stop: it gives [`SourceEvent::Stop`] first,
/// and a Continue with no pointer starts where the source was when it went silent.
///
/// # Specification
///
/// Page numbers are those of the MIDI 1.0 Detailed Specification.
///
/// - **Start** and **Continue** take effect on the next Timing Clock (p. 30), which is the source
///   at beat 0, or where it stopped or was last pointed to. That clock sets the timing anew and
///   gives [`SourceEvent::Start`] with a reading. Either of them while the source plays is
///   redundant and ignored (p. 32).
/// - **Stop** stops the source where its next clock would have been, which is where a Continue
///   resumes (p. 31). A Stop before the clock a Start waits for cancels it.
/// - **Song Position Pointer** moves a source that does not play. It counts *MIDI beats* (sixteenth
///   notes, six clocks each). It may only be sent while stopped (p. 29), so one that arrives while
///   the source plays is not acted on and is counted.
/// - **System Reset** stops the source and puts it at beat 0 (p. 33).
/// - **Timing Clock** gives a reading: the tempo as soon as there is a period, and the position
///   while playing. Sources may send clocks while stopped, which give the tempo alone.
///
/// Other messages are not read. Every call takes constant time and none allocates.
#[derive(Clone, Debug)]
pub struct ClockReader {
    ticks: Ticks,
    transport: Follower,
    /// The number [`Ticks`] gave the latest Timing Clock.
    index: u64,
}

impl Default for ClockReader {
    fn default() -> Self {
        Self::new()
    }
}

impl ClockReader {
    /// Creates a reader of a source that does not play, at beat 0.
    ///
    /// See [`ClockReader`] for an example.
    #[must_use]
    pub fn new() -> Self {
        Self {
            ticks: Ticks::new(MIDI_CLOCK_TICKS),
            transport: Follower::new(),
            index: 0,
        }
    }

    /// Takes a message that arrived at `at` and returns what it says of the source.
    ///
    /// A loss comes first, if the silence before the message was one.
    ///
    /// # Examples
    ///
    /// Pointing a stopped source at its second beat, and continuing from there:
    ///
    /// ```
    /// use tutti_sync_midi::ClockReader;
    /// use tutti_sync_midi::tutti_midi1::U14;
    /// use tutti_sync_midi::tutti_midi1::system::{Common, Message, RealTime};
    /// use tutti_sync_midi::tutti_sync::{Position, SourceEvent};
    /// use tutti_sync_midi::tutti_ump::Instant;
    /// use tutti_sync_midi::tutti_sync::tutti_units::Beat;
    ///
    /// let mut reader = ClockReader::new();
    /// let at = Instant::from_micros(1_000);
    /// let second = Position::Song(Beat::new(1.0));
    ///
    /// // Four sixteenth notes are one beat.
    /// let pointer = Message::Common(Common::SongPositionPointer(U14::new(4).unwrap()));
    /// assert_eq!(reader.receive(pointer, at)[0], SourceEvent::Locate { position: second });
    ///
    /// reader.receive(Message::RealTime(RealTime::Continue), at);
    /// let events = reader.receive(Message::RealTime(RealTime::TimingClock), at);
    /// assert_eq!(events[0], SourceEvent::Start { at, position: second });
    ///
    /// // A pointer while it plays is not acted on.
    /// assert!(reader.receive(pointer, at).is_empty());
    /// assert_eq!(reader.counts().ignored_pointers, 1);
    /// ```
    pub fn receive(&mut self, message: Message, at: Instant) -> ClockEvents {
        let mut events = ClockEvents::new();
        events.extend(self.on_timeout(at));
        if message == Message::RealTime(RealTime::TimingClock) {
            self.clock(at, &mut events);
        } else {
            events.extend(
                self.transport
                    .receive(message)
                    .filter_map(|event| source_event(event, at)),
            );
        }
        events
    }

    /// Returns [`SourceEvent::Lost`] if a playing source has been silent until the
    /// [`deadline`](Self::deadline) and `now` has reached it.
    ///
    /// # Examples
    ///
    /// ```
    /// use tutti_sync_midi::ClockReader;
    /// use tutti_sync_midi::tutti_midi1::system::{Message, RealTime};
    /// use tutti_sync_midi::tutti_sync::SourceEvent;
    /// use tutti_sync_midi::tutti_ump::Instant;
    ///
    /// let mut reader = ClockReader::new();
    /// reader.receive(Message::RealTime(RealTime::Start), Instant::from_micros(0));
    /// for n in 0..48 {
    ///     let at = Instant::from_micros(n * 20_000);
    ///     reader.receive(Message::RealTime(RealTime::TimingClock), at);
    /// }
    ///
    /// // Four periods are 80 ms, so the least silence of 100 ms applies.
    /// let deadline = reader.deadline().unwrap();
    /// assert_eq!(deadline, Instant::from_micros(47 * 20_000 + 100_000));
    /// assert_eq!(reader.on_timeout(deadline), Some(SourceEvent::Lost { at: deadline }));
    /// ```
    pub fn on_timeout(&mut self, now: Instant) -> Option<SourceEvent> {
        let deadline = self.ticks.deadline()?;
        if !(self.ticks.on_timeout(now) && self.transport.mark_lost()) {
            return None;
        }
        Some(SourceEvent::Lost { at: deadline })
    }

    /// Takes a playing source known at `at` to be gone, as when its port is closed, without
    /// waiting for its silence. The loss is at the [`deadline`](Self::deadline) if that had
    /// passed already.
    pub(crate) fn mark_lost(&mut self, at: Instant) -> Option<SourceEvent> {
        let deadline = self.deadline()?;
        self.transport.mark_lost().then(|| SourceEvent::Lost {
            at: at.min(deadline),
        })
    }

    /// Returns when a playing source is lost if no clock arrives before, or `None` when
    /// nothing waits on time.
    #[must_use]
    pub fn deadline(&self) -> Option<Instant> {
        self.ticks
            .deadline()
            .filter(|_| self.transport.is_playing())
    }

    /// Whether the source started, was not heard to stop since, and is not silent after a loss.
    pub(crate) fn plays(&self) -> bool {
        self.transport.is_playing()
            && !(self.transport.is_lost() && self.ticks.deadline().is_none())
    }

    /// Takes note that the source was sent the Song Position `pointer` at `at`: it stands there
    /// now, whether it says so or not. A source that plays ignores it, and one that fell silent
    /// is taken to have stopped. Returns what that says of the source.
    pub(crate) fn point(&mut self, pointer: U14, at: Instant) -> ClockEvents {
        let message = Message::Common(Common::SongPositionPointer(pointer));
        let events = self.transport.receive(message);
        events.filter_map(|event| source_event(event, at)).collect()
    }

    /// Takes a source that was lost for one that stopped, and returns its stop.
    pub(crate) fn take_as_stopped(&mut self, at: Instant) -> Option<SourceEvent> {
        source_event(self.transport.mark_stopped()?, at)
    }

    /// Returns what has been counted.
    #[must_use]
    pub fn counts(&self) -> ClockCounts {
        ClockCounts {
            ticks: self.ticks.counts(),
            ignored_pointers: self.transport.ignored_pointers(),
        }
    }

    fn clock(&mut self, at: Instant, events: &mut ClockEvents) {
        // A source may set its phase anew on the clock it starts on.
        if self.transport.is_starting() {
            self.ticks.anchor(at);
        } else {
            self.ticks.tick(at);
        }
        // There is a tick, so it has a number.
        let index = self.ticks.index().unwrap_or(0);
        // The clocks of a silence, at the period from before it.
        let passed = index.saturating_sub(self.index).saturating_sub(1);
        self.index = index;
        if !self.transport.is_starting() {
            self.transport.mark_missed(passed);
        }
        let mut song = None;
        for event in self
            .transport
            .receive(Message::RealTime(RealTime::TimingClock))
        {
            match event {
                Event::Play(beat) => {
                    events.push(SourceEvent::Start {
                        at,
                        position: Position::Song(beat),
                    });
                    song = Some(beat);
                }
                Event::Tick(beat) => song = Some(beat),
                _ => {}
            }
        }
        // The position between clocks is the filtered one.
        let beat = song.and_then(|beat| {
            let position = self.ticks.position(at)?;
            Some(Beat::new(beat.get() + (position - index as f64) / CLOCKS))
        });
        let tempo = self
            .ticks
            .period()
            .and_then(|period| Bpm::new(60.0 / (CLOCKS * period.get())));
        events.push(SourceEvent::Timing {
            at,
            reading: Reading::Song { beat, tempo },
            locked: self.ticks.state() == TickState::Locked,
        });
    }
}

/// What the source's transport said, as a follower takes it.
fn source_event(event: Event, at: Instant) -> Option<SourceEvent> {
    Some(match event {
        Event::Locate(beat) => SourceEvent::Locate {
            position: Position::Song(beat),
        },
        Event::Stop(beat) => SourceEvent::Stop {
            at,
            position: Some(Position::Song(beat)),
        },
        Event::StoppedUnheard => SourceEvent::Stop { at, position: None },
        _ => return None,
    })
}
