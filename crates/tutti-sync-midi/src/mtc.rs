use tutti_midi1::system::QuarterFrame;
use tutti_sync::arrayvec::ArrayVec;
use tutti_sync::tutti_units::PlaybackRate;
use tutti_sync::{Position, Reading, SourceEvent};
use tutti_ump::Instant;
use tutti_universal_sysex::mtc::{
    self, Direction, Event, FollowerCounts, Labels, Moment, TimeCode,
};
use tutti_universal_sysex::sample_dump::Handshake;

/// The events of one message, in order: at most three, as a loss, a stop and a locate.
pub type MtcEvents = ArrayVec<SourceEvent, 3>;

/// What one call to the follower says, before the origin is taken away: at most three, as above.
type Read = ArrayVec<Event, 3>;

/// Reads the MIDI Time Code of a device, such as a tape machine or a video player.
///
/// *Time code* labels each frame of film or video with hours, minutes, seconds and a frame number.
/// MIDI sends it as small *Quarter Frame* messages while it plays, eight to a *cycle*, and as one
/// *Full Message* when it jumps.
///
/// Give the reader every Quarter Frame ([`receive_quarter_frame`](Self::receive_quarter_frame)), Full Message
/// ([`receive_full_message`](Self::receive_full_message)) and handshake ([`receive_handshake`](Self::receive_handshake)) of one
/// input, in order, and call [`on_timeout`](Self::on_timeout) at [`deadline`](Self::deadline). Pass
/// the events it returns to a [`Follower`](tutti_sync::Follower).
///
/// # Examples
///
/// Time code at 25 frames a second starts once two cycles agree:
///
/// ```
/// use tutti_sync_midi::MtcReader;
/// use tutti_sync_midi::tutti_sync::SourceEvent;
/// use tutti_sync_midi::tutti_ump::Instant;
/// use tutti_sync_midi::tutti_universal_sysex::mtc::{Labels, Rate, TimeCode};
///
/// let midnight = Labels { hours: 0, minutes: 0, seconds: 0, frames: 0 };
/// let mut reader = MtcReader::new(midnight);
///
/// // A Quarter Frame every 10 ms, a cycle every two frames.
/// let mut started = false;
/// for n in 0..16u64 {
///     let cycle = TimeCode::from_frame_count(2 * (n / 8), Rate::Fps25).quarter_frames();
///     let piece = cycle.frames()[(n % 8) as usize];
///     for event in reader.receive_quarter_frame(piece, Instant::from_micros(n * 10_000)) {
///         started |= matches!(event, SourceEvent::Start { .. });
///     }
/// }
/// assert!(started);
/// ```
///
/// # The time it states
///
/// A source's time code counts frames, and your program's song starts at beat 0. `origin` is the
/// time code at beat 0. The time stated is the frames from it to the source's, at the rate the
/// source states: a frame is 1/24, 1/25 or 1/30 s, and 1001/30000 s for drop-frame.
///
/// It is taken the nearer way round a day, so a time code up to twelve hours before the origin is a
/// time before the song. Drop-frame labels are counted, not read as hours and minutes. An origin
/// frame number the rate does not reach is counted on into the next second, and a label drop-frame
/// skips is the next it has.
///
/// The speed is measured from the spacing of the Quarter Frames. A source that states 30 fps
/// non-drop and runs at 29.97, as some do, is read at 0.999 of speed, and its time follows its
/// labels.
///
/// # Starting, stopping and jumping
///
/// - **Start.** Two cycles whose labels agree give a [`SourceEvent::Start`]. After a Full Message
///   the first Quarter Frame gives it, at the time the message said, and the first cycle verifies.
/// - **Standing.** Two cycles with no advance give a [`SourceEvent::Stop`] at the frame they state,
///   and an advance starts it again. A transport may have run some four frames past, and goes back.
/// - **Jumps.** A cycle that does not agree with the one before is kept until the next. If that one
///   agrees with it, the source has moved, and starts again there.
/// - **Silence.** [`SourceEvent::Lost`] after four periods, or 50 ms if that is longer. A source
///   that says nothing when it stops is stopped by the follower's freewheel
///   ([`TIME_CODE_FOLLOW`](crate::TIME_CODE_FOLLOW)).
/// - **Return.** A source that returns where it would by then be, to two frames, goes on. One that
///   returns elsewhere starts again.
///
/// A Full Message while the source is not running is a [`SourceEvent::Locate`]. While it runs, one
/// that states where it is to two frames says nothing, and another stops it and locates.
///
/// # Uneven sources
///
/// A source that reads time code from a video signal (*VITC*) may advance a cycle by one frame or
/// none instead of two. The position is fitted over the last 32 cycles, so such steps do not move
/// it, and a source that advances by two is left as it is. A step of none or one in a source that
/// otherwise advances by two may also be a small move back, of one or two frames: it is taken up
/// over those cycles, and the follower's quarter-beat rule covers what is left.
///
/// A VITC source that does not run at its own speed is read at that speed for the first eight
/// cycles, so a transport may move to it once after the start.
///
/// # Specification
///
/// The rules are those of [`mtc::Follower`], which reads the messages: RP-004 (MIDI Time Code).
///
/// Every call takes a bounded time and none allocates.
#[derive(Clone, Debug)]
pub struct MtcReader {
    origin: Labels,
    follower: mtc::Follower,
}

impl MtcReader {
    /// Creates a reader whose time is counted from the time code `origin`, the one at beat 0.
    ///
    /// Numbers of `origin` out of range are taken in: hours, minutes and seconds are clamped,
    /// frames counted on.
    ///
    /// See [`MtcReader`] for an example.
    #[must_use]
    pub fn new(origin: Labels) -> Self {
        Self {
            origin,
            follower: mtc::Follower::new(),
        }
    }

    /// Changes the time code at beat 0, which the events from now on are counted from.
    ///
    /// Numbers of `origin` out of range are taken in: hours, minutes and seconds are clamped,
    /// frames counted on.
    ///
    /// # Examples
    ///
    /// The song starts at one hour, as on many tapes:
    ///
    /// ```
    /// use tutti_sync_midi::MtcReader;
    /// use tutti_sync_midi::tutti_sync::{Position, SourceEvent};
    /// use tutti_sync_midi::tutti_ump::Instant;
    /// use tutti_sync_midi::tutti_sync::tutti_units::Seconds;
    /// use tutti_sync_midi::tutti_universal_sysex::mtc::{Labels, Rate, TimeCode};
    ///
    /// let midnight = Labels { hours: 0, minutes: 0, seconds: 0, frames: 0 };
    /// let mut reader = MtcReader::new(midnight);
    /// reader.set_origin(Labels { hours: 1, ..midnight });
    ///
    /// // The source is one hour and two seconds in.
    /// let time = TimeCode::from_frame_count(3602 * 25, Rate::Fps25);
    /// let events = reader.receive_full_message(time, Instant::from_micros(0));
    /// let position = Position::Time(Seconds::new(2.0));
    /// assert_eq!(events[0], SourceEvent::Locate { position });
    /// ```
    pub fn set_origin(&mut self, origin: Labels) {
        self.origin = origin;
    }

    /// Takes a Quarter Frame that arrived at `at`, and returns what it says of the source.
    ///
    /// See [`MtcReader`] for an example.
    pub fn receive_quarter_frame(&mut self, frame: QuarterFrame, at: Instant) -> MtcEvents {
        let mut read = Read::new();
        self.follower.receive_quarter_frame(frame, at, &mut read);
        self.events(read)
    }

    /// Takes a Full Message that arrived at `at`, and returns what it says of the source.
    ///
    /// # Examples
    ///
    /// A source that is not running is moved to 2 seconds:
    ///
    /// ```
    /// use tutti_sync_midi::MtcReader;
    /// use tutti_sync_midi::tutti_sync::{Position, SourceEvent};
    /// use tutti_sync_midi::tutti_ump::Instant;
    /// use tutti_sync_midi::tutti_sync::tutti_units::Seconds;
    /// use tutti_sync_midi::tutti_universal_sysex::mtc::{Labels, Rate, TimeCode};
    ///
    /// let midnight = Labels { hours: 0, minutes: 0, seconds: 0, frames: 0 };
    /// let mut reader = MtcReader::new(midnight);
    ///
    /// // Frame 50 at 25 frames a second.
    /// let time = TimeCode::from_frame_count(50, Rate::Fps25);
    /// let events = reader.receive_full_message(time, Instant::from_micros(0));
    /// let position = Position::Time(Seconds::new(2.0));
    /// assert_eq!(events[0], SourceEvent::Locate { position });
    /// assert_eq!(reader.time_code(), Some(time));
    /// ```
    pub fn receive_full_message(&mut self, time: TimeCode, at: Instant) -> MtcEvents {
        let mut read = Read::new();
        self.follower.receive_full_message(time, at, &mut read);
        self.events(read)
    }

    /// Takes a handshaking message that arrived at `at`.
    ///
    /// A NAK says a running source has stopped, and any other says nothing.
    ///
    /// # Examples
    ///
    /// A NAK while nothing runs says nothing either:
    ///
    /// ```
    /// use tutti_sync_midi::MtcReader;
    /// use tutti_sync_midi::tutti_midi1::U7;
    /// use tutti_sync_midi::tutti_ump::Instant;
    /// use tutti_sync_midi::tutti_universal_sysex::mtc::Labels;
    /// use tutti_sync_midi::tutti_universal_sysex::sample_dump::{Handshake, HandshakeFlag};
    ///
    /// let midnight = Labels { hours: 0, minutes: 0, seconds: 0, frames: 0 };
    /// let mut reader = MtcReader::new(midnight);
    /// let nak = Handshake { flag: HandshakeFlag::Nak, packet: U7::new(0).unwrap() };
    /// assert!(reader.receive_handshake(nak, Instant::from_micros(0)).is_empty());
    /// ```
    pub fn receive_handshake(&mut self, handshake: Handshake, at: Instant) -> MtcEvents {
        let mut read = Read::new();
        self.follower.receive_handshake(handshake, at, &mut read);
        self.events(read)
    }

    /// Returns [`SourceEvent::Lost`] if a rolling source has been silent until the
    /// [`deadline`](Self::deadline) and `now` has reached it.
    ///
    /// # Examples
    ///
    /// ```
    /// use tutti_sync_midi::MtcReader;
    /// use tutti_sync_midi::tutti_sync::SourceEvent;
    /// use tutti_sync_midi::tutti_ump::Instant;
    /// use tutti_sync_midi::tutti_universal_sysex::mtc::{Labels, Rate, TimeCode};
    ///
    /// let midnight = Labels { hours: 0, minutes: 0, seconds: 0, frames: 0 };
    /// let mut reader = MtcReader::new(midnight);
    /// for n in 0..16u64 {
    ///     let cycle = TimeCode::from_frame_count(2 * (n / 8), Rate::Fps25).quarter_frames();
    ///     let piece = cycle.frames()[(n % 8) as usize];
    ///     reader.receive_quarter_frame(piece, Instant::from_micros(n * 10_000));
    /// }
    ///
    /// // 50 ms after the last piece, which came at 150 ms.
    /// let deadline = reader.deadline().unwrap();
    /// assert_eq!(deadline, Instant::from_micros(200_000));
    /// assert_eq!(reader.on_timeout(deadline), Some(SourceEvent::Lost { at: deadline }));
    /// ```
    pub fn on_timeout(&mut self, now: Instant) -> Option<SourceEvent> {
        let mut read = Read::new();
        self.follower.on_timeout(now, &mut read);
        self.events(read).first().copied()
    }

    /// Takes a rolling source known at `at` to be gone, as when its port is closed, without
    /// waiting for its silence. The loss is at the [`deadline`](Self::deadline) if that had
    /// passed already.
    pub(crate) fn mark_lost(&mut self, at: Instant) -> Option<SourceEvent> {
        let mut read = Read::new();
        self.follower.mark_lost(at, &mut read);
        self.events(read).first().copied()
    }

    /// Returns when a rolling source is lost if no Quarter Frame arrives before, or `None`
    /// when nothing waits on time.
    #[must_use]
    pub fn deadline(&self) -> Option<Instant> {
        self.follower.deadline()
    }

    /// Returns the time code of the frame the source was last known to be in, or `None` before
    /// a Full Message or a lock.
    #[must_use]
    pub fn time_code(&self) -> Option<TimeCode> {
        self.follower.time()
    }

    /// Returns whether the time code runs backwards.
    #[must_use]
    pub fn is_reversed(&self) -> bool {
        self.follower.direction() == Direction::Reverse
    }

    /// Returns what has been counted.
    #[must_use]
    pub fn counts(&self) -> FollowerCounts {
        self.follower.counts()
    }

    /// Whether the source rolls, and was not lost since.
    pub(crate) fn plays(&self) -> bool {
        self.follower.is_running()
    }

    fn events(&self, read: Read) -> MtcEvents {
        read.into_iter().map(|event| self.event(event)).collect()
    }

    /// `event` with its time counted from the origin.
    fn event(&self, event: Event) -> SourceEvent {
        let position = |time: Moment| Position::Time(time.seconds_since(self.origin));
        match event {
            Event::Cued { time } | Event::Located { time } => SourceEvent::Locate {
                position: position(time),
            },
            Event::Started { at, time } => SourceEvent::Start {
                at,
                position: position(time),
            },
            Event::Reading {
                at,
                time,
                speed,
                locked,
            } => SourceEvent::Timing {
                at,
                reading: Reading::Time {
                    time: Some(time.seconds_since(self.origin)),
                    speed: PlaybackRate::new(speed),
                },
                locked,
            },
            Event::Stopped { at, time } => SourceEvent::Stop {
                at,
                position: time.map(position),
            },
            Event::Lost { at } => SourceEvent::Lost { at },
        }
    }
}
