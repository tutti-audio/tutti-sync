//! Reads a source off the packets of an input.

use alloc::boxed::Box;
use core::time::Duration;

use tutti_midi1::U14;
use tutti_midi1::system::{Common, Message as SystemMessage, QuarterFrame, RealTime};
use tutti_sync::arrayvec::ArrayVec;
use tutti_sync::{Position, Reading, SourceEvent};
use tutti_ump::{Group, Instant, Message, Ump};
use tutti_universal_sysex::mtc::{self, Labels, TimeCode};
use tutti_universal_sysex::sample_dump::{self, Handshake, HandshakeFlag};
use tutti_universal_sysex::universal::{
    self, NonRealTime, RealTime as UniversalRealTime, Received,
};
use tutti_universal_sysex::{DeviceId, Universal};

use crate::ClockEvents;
use crate::clock::ClockReader;
use crate::mtc::MtcReader;

/// The groups a connection has, each with a source of its own.
const GROUPS: usize = Group::MAX.get() as usize + 1;
/// How long the chosen group sends nothing before another takes its place.
const SILENT: Duration = Duration::from_secs(2);

/// The events of one packet, in order.
pub type PacketEvents = ArrayVec<SourceEvent, 4>;

/// Reads the MIDI Clock or MIDI Time Code of a source off the packets of an input.
///
/// It is a [`ClockReader`] or an [`MtcReader`] with the work of getting at their messages done:
/// give it every packet of the input with the time it arrived, and pass the [`SourceEvent`]s it
/// returns to a [`Follower`](tutti_sync::Follower). Call [`on_timeout`](Self::on_timeout) at
/// [`deadline`](Self::deadline) to notice a source that has gone silent.
///
/// # One group
///
/// A *group* is one of the 16 streams of a connection, and each may have a clock of its own. The
/// reader reads all of them apart, so nothing one group sends changes what was read of another,
/// and passes on the events of one.
///
/// A group is chosen by its first Timing Clock, or for time code its first Quarter Frame. Until
/// then the events of every group come out, such as a move of a stopped source. From then on only
/// those of the chosen group do.
///
/// Another group takes the place of the chosen one in two cases:
///
/// - Its source starts while the chosen one is not known to play: it stands, is lost, or has
///   played since before the port was opened. Many devices send clocks all the time, and one that
///   only does that does not keep out the one that is played.
/// - It sends a Timing Clock or a Quarter Frame, and the chosen one has sent nothing the reader
///   uses for 2 s.
///
/// Two seconds are well past the silence after which a running source is taken for lost, at most
/// 0.8 s, so a device that only skipped a few clocks keeps its place. If the loss has not been told
/// yet, it comes out first. A source that was heard to start before then starts at the place it
/// has reached.
///
/// A Timing Clock does not say whether the source plays or stands. A clock that comes back within
/// those 2 s is taken to play on. After a longer silence the source counts as stopped until it
/// sends Start or Continue, on every group. A follower that freewheels without a limit
/// stops then too. Time code says where it is, and goes on from there.
///
/// [`on_close`](Self::on_close), which you call when the port closes, ends the choice at once.
///
/// # Device IDs
///
/// A Full Message and a handshake carry a *Device ID*. The reader takes them whatever it says:
/// RP-004 defines the Full Message with `7F`, for the whole system, only, so another ID is a
/// sender's slip and not a message for somebody else, and a reader that follows a source is not a
/// device that is asked to respond. To tell devices apart all the same, create the reader with
/// [`time_code_for_device`](Self::time_code_for_device).
///
/// # Examples
///
/// The clock of a drum machine on group 1, beside another on group 2:
///
/// ```
/// use tutti_sync_midi::PacketReader;
/// use tutti_sync_midi::tutti_ump::{Group, Instant, Message, Ump};
/// use tutti_sync_midi::tutti_midi1::system::{Message as System, RealTime};
///
/// let mut reader = PacketReader::midi_clock();
/// let packet = |group, message| Ump::from(Message::System(group, System::RealTime(message)));
/// let (first, other) = (Group::MIN, Group::new(1).unwrap());
///
/// let at = Instant::from_micros(1_000);
/// reader.receive(packet(first, RealTime::Start), at);
/// assert!(!reader.receive(packet(first, RealTime::TimingClock), at).is_empty());
/// assert_eq!(reader.group(), Some(first));
/// assert!(reader.receive(packet(other, RealTime::TimingClock), at).is_empty());
/// ```
#[derive(Debug)]
pub struct PacketReader {
    sources: SourceReaders,
    /// The chosen group.
    group: Option<Group>,
    /// When each group last sent something the reader uses.
    spoke: [Instant; GROUPS],
    /// Whether the chosen group took over while it played, and its start has not come out yet.
    must_start: bool,
}

/// A reader for each group.
#[derive(Debug)]
enum SourceReaders {
    Clock(Box<[ClockReader]>),
    TimeCode {
        start: Labels,
        readers: Box<[MtcReader]>,
        /// Joins the packets of each group's Full Messages and handshakes.
        messages: Box<[universal::Reader]>,
    },
}

/// What a packet says that a reader uses.
#[derive(Clone, Copy)]
enum Used {
    Clock(SystemMessage),
    QuarterFrame(QuarterFrame),
    FullMessage(TimeCode),
    Nak(Handshake),
}

impl Used {
    /// Whether the source that sends this is running, so that its group can be chosen.
    fn chooses_group(self) -> bool {
        matches!(
            self,
            Self::Clock(SystemMessage::RealTime(RealTime::TimingClock)) | Self::QuarterFrame(_)
        )
    }
}

/// A reader of each group's Universal messages, for `device` or for any.
fn messages(device: Option<DeviceId>) -> Box<[universal::Reader]> {
    Group::all()
        .map(|group| match device {
            Some(device) => universal::Reader::new(group, device),
            None => universal::Reader::for_any_device(group),
        })
        .collect()
}

impl PacketReader {
    /// Creates a reader of MIDI Clock.
    ///
    /// See [`PacketReader`] for an example.
    #[must_use]
    pub fn midi_clock() -> Self {
        let readers = Group::all().map(|_| ClockReader::new()).collect();
        Self::with(SourceReaders::Clock(readers))
    }

    /// Creates a reader of MIDI Time Code, whose time `start` is where the song begins.
    ///
    /// # Examples
    ///
    /// ```
    /// use tutti_sync_midi::PacketReader;
    /// use tutti_sync_midi::tutti_universal_sysex::mtc::Labels;
    ///
    /// let start = Labels { hours: 1, minutes: 0, seconds: 0, frames: 0 };
    /// let reader = PacketReader::time_code(start);
    /// assert_eq!(reader.group(), None);
    /// ```
    #[must_use]
    pub fn time_code(start: Labels) -> Self {
        Self::time_code_from(start, None)
    }

    /// Creates a reader of MIDI Time Code, as [`time_code`](Self::time_code) does, that takes a
    /// Full Message or a handshake only if it names `device` or all devices (`7F`), in place of
    /// [any Device ID](Self#device-ids).
    ///
    /// # Examples
    ///
    /// ```
    /// use tutti_sync_midi::PacketReader;
    /// use tutti_sync_midi::tutti_universal_sysex::DeviceId;
    /// use tutti_sync_midi::tutti_universal_sysex::mtc::Labels;
    ///
    /// let start = Labels { hours: 1, minutes: 0, seconds: 0, frames: 0 };
    /// let reader = PacketReader::time_code_for_device(start, DeviceId::new(5).unwrap());
    /// assert_eq!(reader.group(), None);
    /// ```
    #[must_use]
    pub fn time_code_for_device(start: Labels, device: DeviceId) -> Self {
        Self::time_code_from(start, Some(device))
    }

    fn time_code_from(start: Labels, device: Option<DeviceId>) -> Self {
        let readers = Group::all().map(|_| MtcReader::new(start)).collect();
        Self::with(SourceReaders::TimeCode {
            start,
            readers,
            messages: messages(device),
        })
    }

    fn with(sources: SourceReaders) -> Self {
        Self {
            sources,
            group: None,
            spoke: [Instant::from_micros(0); GROUPS],
            must_start: false,
        }
    }

    /// Takes a packet of the input, which arrived at `at`, and returns what it says of the
    /// source.
    ///
    /// A packet of a group whose events [do not come out](Self#one-group), or one that the source
    /// does not send, says nothing. A silence of the chosen group that had lasted too long by
    /// `at` comes before the events of a packet that has some, as
    /// [`on_timeout`](Self::on_timeout) gives it.
    ///
    /// See [`PacketReader`] for an example.
    pub fn receive(&mut self, packet: Ump, at: Instant) -> PacketEvents {
        let mut events = PacketEvents::new();
        let Some(group) = packet.group() else {
            return events;
        };
        let Some(used) = self.used(packet) else {
            return events;
        };
        let index = usize::from(group.get());
        let silence = |spoke: Instant| at.saturating_duration_since(spoke);
        // A silence of this group comes first, and only the chosen one's is told.
        let mut before = PacketEvents::new();
        before.extend(self.time_out(group, at));
        if let (
            SourceReaders::Clock(readers),
            Used::Clock(SystemMessage::RealTime(RealTime::TimingClock)),
        ) = (&mut self.sources, &used)
            && silence(self.spoke[index]) >= SILENT
        {
            // A clock alone does not say whether the source still plays.
            before.extend(readers[index].take_as_stopped(at));
        }
        self.spoke[index] = at;
        // Every group's reader takes its own, chosen or not.
        let read: PacketEvents = match (&mut self.sources, used) {
            (SourceReaders::Clock(readers), Used::Clock(message)) => {
                let read = readers[index].receive(message, at);
                read.into_iter().collect()
            }
            (SourceReaders::TimeCode { readers, .. }, Used::QuarterFrame(piece)) => {
                let read = readers[index].receive_quarter_frame(piece, at);
                read.into_iter().collect()
            }
            (SourceReaders::TimeCode { readers, .. }, Used::FullMessage(time)) => {
                let read = readers[index].receive_full_message(time, at);
                read.into_iter().collect()
            }
            (SourceReaders::TimeCode { readers, .. }, Used::Nak(handshake)) => {
                let read = readers[index].receive_handshake(handshake, at);
                read.into_iter().collect()
            }
            // `used` gives each reader only its own.
            _ => PacketEvents::new(),
        };
        match self.group {
            Some(chosen) if chosen == group => events.extend(before),
            Some(chosen) => {
                let starts = read
                    .iter()
                    .any(|event| matches!(event, SourceEvent::Start { .. }));
                let spoke = self.spoke[usize::from(chosen.get())];
                let is_silent = used.chooses_group() && silence(spoke) >= SILENT;
                if !is_silent && (self.plays(chosen, at) || !starts) {
                    return events;
                }
                events.extend(self.on_timeout(at));
                self.group = Some(group);
                self.must_start = self.plays(group, at) && !starts;
            }
            None if used.chooses_group() => self.group = Some(group),
            None => {}
        }
        for event in read {
            events.extend(self.missed_start(event));
            events.push(event);
        }
        events
    }

    /// Whether the source of `group` is known to play at `now`.
    fn plays(&self, group: Group, now: Instant) -> bool {
        let index = usize::from(group.get());
        let (plays, deadline) = match &self.sources {
            SourceReaders::Clock(readers) => (readers[index].plays(), readers[index].deadline()),
            SourceReaders::TimeCode { readers, .. } => {
                (readers[index].plays(), readers[index].deadline())
            }
        };
        plays && deadline.is_none_or(|deadline| now <= deadline)
    }

    /// Returns the start of a source that took over, if `event` shows that it was playing by
    /// then: its own start did not come out.
    fn missed_start(&mut self, event: SourceEvent) -> Option<SourceEvent> {
        if !self.must_start {
            return None;
        }
        let SourceEvent::Timing { at, reading, .. } = event else {
            // A stop or a move says where it is.
            self.must_start = false;
            return None;
        };
        let position = match reading {
            Reading::Song { beat, .. } => beat.map(Position::Song),
            Reading::Time { time, .. } => time.map(Position::Time),
        }?;
        self.must_start = false;
        Some(SourceEvent::Start { at, position })
    }

    /// Returns what `packet` says that the reader uses, joining the System Exclusive of time
    /// code as it goes.
    fn used(&mut self, packet: Ump) -> Option<Used> {
        let message = packet.decode();
        match &mut self.sources {
            SourceReaders::Clock(_) => match message {
                Ok(Message::System(_, message)) if is_clock_message(message) => {
                    Some(Used::Clock(message))
                }
                _ => None,
            },
            SourceReaders::TimeCode { messages, .. } => {
                if let Ok(Message::System(_, message)) = message {
                    let SystemMessage::Common(Common::QuarterFrame(piece)) = message else {
                        return None;
                    };
                    return Some(Used::QuarterFrame(piece));
                }
                let group = usize::from(packet.group()?.get());
                let Received::Message(addressed) = messages[group].push(packet)? else {
                    return None;
                };
                match addressed.message {
                    Universal::RealTime(UniversalRealTime::MidiTimeCode(
                        mtc::Message::FullMessage(time),
                    )) => Some(Used::FullMessage(time)),
                    Universal::NonRealTime(NonRealTime::SampleDump(
                        sample_dump::Message::Handshake(handshake),
                    )) if handshake.flag == HandshakeFlag::Nak => Some(Used::Nak(handshake)),
                    _ => None,
                }
            }
        }
    }

    /// Returns the chosen [group](Self#one-group), or `None` until one has sent a Timing Clock
    /// or a Quarter Frame.
    ///
    /// See [`PacketReader`] for an example.
    #[must_use]
    pub const fn group(&self) -> Option<Group> {
        self.group
    }

    /// The time code the chosen group was last known to be in: none for MIDI Clock. While no
    /// group is chosen it is that of a Full Message, which chooses none.
    pub(crate) fn time_code_read(&self) -> Option<TimeCode> {
        let SourceReaders::TimeCode { readers, .. } = &self.sources else {
            return None;
        };
        match self.group {
            Some(group) => readers[usize::from(group.get())].time_code(),
            None => readers.iter().find_map(MtcReader::time_code),
        }
    }

    /// Takes note that the followed device was sent the Song Position `pointer` at `at`, as
    /// [`ClockReader::point`] does. It chooses no group: while none is chosen, every group's
    /// reader takes it, so that whichever the device speaks on has it.
    pub(crate) fn point(&mut self, pointer: U14, at: Instant) -> ClockEvents {
        let SourceReaders::Clock(readers) = &mut self.sources else {
            return ClockEvents::new();
        };
        match self.group {
            Some(group) => readers[usize::from(group.get())].point(pointer, at),
            None => readers
                .iter_mut()
                .map(|reader| reader.point(pointer, at))
                .fold(ClockEvents::new(), |all, events| {
                    if all.is_empty() { events } else { all }
                }),
        }
    }

    /// Whether the chosen group's source plays, as far as has been heard of it.
    pub(crate) fn source_plays(&self) -> bool {
        self.group.is_some_and(|group| {
            let index = usize::from(group.get());
            match &self.sources {
                SourceReaders::Clock(readers) => readers[index].plays(),
                SourceReaders::TimeCode { readers, .. } => readers[index].plays(),
            }
        })
    }

    /// Takes note that the port closed at `at`. A source that was running is lost at once (at
    /// `at`, or at its [`deadline`](Self::deadline) if that had passed already), and
    /// the reader is then as new. A device that played on meanwhile has no place in the song until
    /// it sends its next Start or Continue, or for time code until its next Quarter Frames.
    ///
    /// # Examples
    ///
    /// ```
    /// use tutti_sync_midi::PacketReader;
    /// use tutti_sync_midi::tutti_sync::SourceEvent;
    /// use tutti_sync_midi::tutti_ump::{Group, Instant, Message, Ump};
    /// use tutti_sync_midi::tutti_midi1::system::{Message as System, RealTime};
    ///
    /// let mut reader = PacketReader::midi_clock();
    /// let packet = |message| Ump::from(Message::System(Group::MIN, System::RealTime(message)));
    /// reader.receive(packet(RealTime::Start), Instant::from_micros(0));
    /// for tick in 0..24 {
    ///     reader.receive(packet(RealTime::TimingClock), Instant::from_micros(tick * 20_000));
    /// }
    ///
    /// let at = Instant::from_micros(470_000);
    /// assert_eq!(reader.on_close(at), Some(SourceEvent::Lost { at }));
    /// assert_eq!(reader.group(), None);
    /// assert_eq!(reader.on_close(at), None);
    /// ```
    pub fn on_close(&mut self, at: Instant) -> Option<SourceEvent> {
        let lost = self.group.and_then(|group| {
            let index = usize::from(group.get());
            match &mut self.sources {
                SourceReaders::Clock(readers) => readers[index].mark_lost(at),
                SourceReaders::TimeCode { readers, .. } => readers[index].mark_lost(at),
            }
        });
        match &mut self.sources {
            SourceReaders::Clock(readers) => readers.fill_with(ClockReader::new),
            SourceReaders::TimeCode {
                start,
                readers,
                messages,
            } => {
                readers.fill_with(|| MtcReader::new(*start));
                // The rest of a message that was cut off will not come.
                messages.iter_mut().for_each(universal::Reader::reset);
            }
        }
        self.group = None;
        self.must_start = false;
        lost
    }

    /// Takes the chosen source for lost if it has been silent too long by `now`. See
    /// [`ClockReader::on_timeout`] and [`MtcReader::on_timeout`].
    ///
    /// # Examples
    ///
    /// Nothing is lost before anything was read:
    ///
    /// ```
    /// use tutti_sync_midi::PacketReader;
    /// use tutti_sync_midi::tutti_ump::Instant;
    ///
    /// let mut reader = PacketReader::midi_clock();
    /// assert_eq!(reader.on_timeout(Instant::from_micros(10_000_000)), None);
    /// assert_eq!(reader.deadline(), None);
    /// ```
    pub fn on_timeout(&mut self, now: Instant) -> Option<SourceEvent> {
        self.time_out(self.group?, now)
    }

    fn time_out(&mut self, group: Group, now: Instant) -> Option<SourceEvent> {
        let index = usize::from(group.get());
        match &mut self.sources {
            SourceReaders::Clock(readers) => readers[index].on_timeout(now),
            SourceReaders::TimeCode { readers, .. } => readers[index].on_timeout(now),
        }
    }

    /// Returns when [`on_timeout`](Self::on_timeout) is due, or `None` while no silence would
    /// say anything.
    ///
    /// See [`on_timeout`](Self::on_timeout) for an example.
    #[must_use]
    pub fn deadline(&self) -> Option<Instant> {
        let index = usize::from(self.group?.get());
        match &self.sources {
            SourceReaders::Clock(readers) => readers[index].deadline(),
            SourceReaders::TimeCode { readers, .. } => readers[index].deadline(),
        }
    }
}

/// Whether a [`ClockReader`] acts on `message`.
fn is_clock_message(message: SystemMessage) -> bool {
    matches!(
        message,
        SystemMessage::RealTime(
            RealTime::TimingClock
                | RealTime::Start
                | RealTime::Continue
                | RealTime::Stop
                | RealTime::Reset
        ) | SystemMessage::Common(Common::SongPositionPointer(_))
    )
}
