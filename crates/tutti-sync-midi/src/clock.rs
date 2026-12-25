use tutti_midi1::system::{Common, Message, RealTime};
use tutti_sync::arrayvec::ArrayVec;
use tutti_sync::tutti_ump::Instant;
use tutti_sync::tutti_units::{Beat, Bpm};
use tutti_sync::{Position, Reading, SourceEvent, TickCounts, TickSettings, TickState, Ticks};

/// Timing Clocks to a quarter note.
const CLOCKS: f64 = Message::TIMING_CLOCKS_PER_QUARTER_NOTE as f64;
/// Timing Clocks to a MIDI beat, a sixteenth note, the unit of a Song Position Pointer.
const CLOCKS_PER_MIDI_BEAT: u64 = Message::TIMING_CLOCKS_PER_QUARTER_NOTE as u64 / 4;

/// The events of one message, in order: at most three, a loss, a stop and a locate.
pub type ClockEvents = ArrayVec<SourceEvent, 3>;

/// What a [`ClockReader`] has counted since it was made.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ClockCounts {
    /// What its [`Ticks`] counted of the Timing Clocks.
    pub ticks: TickCounts,
    /// Song Position Pointers that arrived while the source played, and were not acted on.
    pub ignored_pointers: u64,
}

/// Which message the next Timing Clock starts the source by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pending {
    Start,
    Continue,
}

/// Reads MIDI Clock into [`SourceEvent`]s.
///
/// Beats are quarter notes, counted from the source's Start: a Timing Clock is a 24th of one,
/// and a Song Position Pointer's MIDI beat a sixteenth note, six clocks.
///
/// - **Start** and **Continue** take effect on the next Timing Clock (MIDI 1.0 Detailed
///   Specification, p. 30), which is the source at beat 0, or where it stopped or was last
///   pointed to. That clock sets the phase anew and gives [`SourceEvent::Start`] with a
///   reading. Either of them while the source plays is redundant and ignored (p. 32).
/// - **Stop** stops the source where its next clock would have been, which is where a Continue
///   resumes (p. 31). A Stop before the clock a Start waits for cancels it.
/// - **Song Position Pointer** moves a source that does not play. It may only be sent then
///   (p. 29), so one that arrives while the source plays is not acted on and is counted.
/// - **System Reset** stops the source and puts it at beat 0 (p. 33).
/// - **Timing Clock** gives a reading: the tempo as soon as there is a period, and the position
///   while playing. Sources may send clocks while stopped, which give the tempo alone.
/// - **Silence** is [`Ticks`]' rule. While playing it gives [`SourceEvent::Lost`]; the source
///   still counts as playing, and when its clocks return the silence is counted as clocks of
///   the last period.
/// - **After a silence**, a source may have stopped without being heard to. A Start is then
///   taken, and a Continue or a Song Position Pointer says that it did stop: it gives
///   [`SourceEvent::Stop`] first, and a Continue with no pointer starts where the source was
///   when it went silent.
///
/// Other messages are not read. Every call takes constant time and none allocates.
///
/// # Examples
///
/// ```
/// use tutti_sync_midi::ClockReader;
/// use tutti_sync_midi::tutti_midi1::system::{Message, RealTime};
/// use tutti_sync_midi::tutti_sync::{Position, SourceEvent};
/// use tutti_sync_midi::tutti_sync::tutti_ump::Instant;
/// use tutti_sync_midi::tutti_sync::tutti_units::Beat;
///
/// let mut reader = ClockReader::new();
/// let at = Instant::from_micros(1_000);
/// assert!(reader.read(Message::RealTime(RealTime::Start), at).is_empty());
///
/// // The first clock is where the source starts.
/// let events = reader.read(Message::RealTime(RealTime::TimingClock), at);
/// assert_eq!(events[0], SourceEvent::Start { at, position: Position::Song(Beat::ZERO) });
/// ```
#[derive(Clone, Debug)]
pub struct ClockReader {
    ticks: Ticks,
    playing: bool,
    pending: Option<Pending>,
    /// The clock a source at rest resumes from, in clocks from the start.
    resume: u64,
    /// A tick's number and the clock of the song it was, set by the latest start.
    origin: (u64, u64),
    /// The clock of the song of the latest Timing Clock while playing.
    latest: u64,
    /// Lost while playing, and no Start or Stop since: it may have stopped unheard.
    lost: bool,
    ignored_pointers: u64,
}

impl Default for ClockReader {
    fn default() -> Self {
        Self::new()
    }
}

impl ClockReader {
    /// Creates a reader of a source that does not play, at beat 0.
    #[must_use]
    pub fn new() -> Self {
        Self {
            ticks: Ticks::new(TickSettings::MIDI_CLOCK),
            playing: false,
            pending: None,
            resume: 0,
            origin: (0, 0),
            latest: 0,
            lost: false,
            ignored_pointers: 0,
        }
    }

    /// Takes a message that arrived at `at` and returns what it says of the source, with a
    /// loss first if the silence before it was one.
    pub fn read(&mut self, message: Message, at: Instant) -> ClockEvents {
        let mut events = ClockEvents::new();
        events.extend(self.on_timeout(at));
        match message {
            Message::RealTime(RealTime::TimingClock) => self.clock(at, &mut events),
            Message::RealTime(RealTime::Start) => {
                // Redundant while playing, unless it may have stopped unheard.
                if !self.playing || self.lost {
                    self.pending = Some(Pending::Start);
                }
            }
            Message::RealTime(RealTime::Continue) => {
                self.stopped_unheard(at, &mut events);
                if !self.playing && self.pending.is_none() {
                    self.pending = Some(Pending::Continue);
                }
            }
            Message::RealTime(RealTime::Stop) => {
                self.pending = None;
                self.lost = false;
                if self.playing {
                    self.playing = false;
                    self.resume = self.latest.saturating_add(1);
                    events.push(SourceEvent::Stop {
                        at,
                        position: Some(Position::Song(beat_of(self.resume as f64))),
                    });
                }
            }
            Message::Common(Common::SongPositionPointer(midi_beats)) => {
                self.stopped_unheard(at, &mut events);
                if self.playing || self.pending == Some(Pending::Start) {
                    self.ignored_pointers = self.ignored_pointers.saturating_add(1);
                } else {
                    self.resume = u64::from(midi_beats.get()) * CLOCKS_PER_MIDI_BEAT;
                    events.push(SourceEvent::Locate {
                        position: Position::Song(beat_of(self.resume as f64)),
                    });
                }
            }
            Message::RealTime(RealTime::Reset) => {
                self.pending = None;
                self.lost = false;
                self.resume = 0;
                events.push(if core::mem::take(&mut self.playing) {
                    SourceEvent::Stop {
                        at,
                        position: Some(Position::Song(Beat::ZERO)),
                    }
                } else {
                    SourceEvent::Locate {
                        position: Position::Song(Beat::ZERO),
                    }
                });
            }
            _ => {}
        }
        events
    }

    /// Returns [`SourceEvent::Lost`] if a playing source has been silent until the
    /// [`deadline`](Self::deadline) and `now` has reached it.
    pub fn on_timeout(&mut self, now: Instant) -> Option<SourceEvent> {
        let deadline = self.ticks.deadline()?;
        if !(self.ticks.on_timeout(now) && self.playing) {
            return None;
        }
        self.lost = true;
        // Where a Continue starts if the source stopped in the silence.
        self.resume = self.latest.saturating_add(1);
        Some(SourceEvent::Lost { at: deadline })
    }

    /// Returns when a playing source is lost if no clock arrives before, or `None` when
    /// nothing waits on time.
    #[must_use]
    pub fn deadline(&self) -> Option<Instant> {
        self.ticks.deadline().filter(|_| self.playing)
    }

    /// Returns what has been counted.
    #[must_use]
    pub fn counts(&self) -> ClockCounts {
        ClockCounts {
            ticks: self.ticks.counts(),
            ignored_pointers: self.ignored_pointers,
        }
    }

    /// Takes a message only a source that does not play sends: one lost while playing has
    /// stopped without being heard to.
    fn stopped_unheard(&mut self, at: Instant, events: &mut ClockEvents) {
        if self.playing && self.lost {
            self.playing = false;
            self.lost = false;
            events.push(SourceEvent::Stop { at, position: None });
        }
    }

    fn clock(&mut self, at: Instant, events: &mut ClockEvents) {
        let start = self.pending.take();
        match start {
            // A source may set its phase anew on the clock it starts on.
            Some(_) => self.ticks.anchor(at),
            None => self.ticks.tick(at),
        };
        // There is a tick, so it has a number.
        let index = self.ticks.index().unwrap_or(0);
        if let Some(start) = start {
            let clock = match start {
                Pending::Start => 0,
                Pending::Continue => self.resume,
            };
            self.origin = (index, clock);
            self.playing = true;
            self.lost = false;
            events.push(SourceEvent::Start {
                at,
                position: Position::Song(beat_of(clock as f64)),
            });
        }
        let mut beat = None;
        if self.playing {
            let (tick, clock) = self.origin;
            self.latest = clock.saturating_add(index.saturating_sub(tick));
            beat = self
                .ticks
                .position(at)
                .map(|position| beat_of(clock as f64 + (position - tick as f64)));
        }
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

/// The beat of the clock `clock` of the song.
fn beat_of(clock: f64) -> Beat {
    Beat::new(clock / CLOCKS)
}
