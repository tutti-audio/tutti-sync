use crate::event::{Position, Reading, SourceEvent};
use crate::history::{Past, is_near};
use crate::trim::Trim;
use arrayvec::ArrayVec;
use core::time::Duration;
use tutti_timeline::tutti_tempo::TempoMap;
use tutti_timeline::{At, Command, LoopRegion, Playback, StopMode, Transport};
use tutti_ump::Instant;
use tutti_units::{Beat, Bpm, Frame, PlaybackRate, Samples, Seconds};

/// The time between two tempo corrections of a locked source, in seconds.
const INTERVAL: f64 = 0.25;
/// The position error past which the transport is moved and not trimmed, in beats.
const SLIP_BEATS: f64 = 0.25;
/// How long the error must stay past [`SLIP_BEATS`], in seconds of [`Heard::at`].
const SLIP_SECONDS: f64 = 0.5;

/// The commands of one call, in the order to give them to the
/// [`Machine`](tutti_timeline::Machine), which runs the transport.
pub type Commands = ArrayVec<Command, 4>;

/// When one frame of your audio output is heard, on the clock of the input.
///
/// A *frame* is one sample for each channel. The follower needs one such pair to line up the two
/// clocks: the frame `frame` is heard at `at`.
///
/// Take it from your block clock and your output's latency (the time sound takes to reach the
/// speakers), and smooth it. The follower does not filter it, so it should be good to about a
/// millisecond.
///
/// See [`Follower`] for an example.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Heard {
    /// A frame of the graph's output.
    pub frame: Frame,
    /// The instant of the input's clock at which that frame is heard.
    pub at: Instant,
}

/// What the transport does when a source that was playing goes silent.
///
/// *Freewheeling* is rolling on without the source, as a wheel does with nothing driving it.
///
/// # Examples
///
/// Waiting half a second for a cable that may come loose:
///
/// ```
/// use tutti_sync::{FollowSettings, Freewheel};
/// use tutti_sync::tutti_units::Seconds;
///
/// let mut settings = FollowSettings::MIDI_CLOCK;
/// settings.freewheel = Freewheel::For(Seconds::new(0.5));
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Freewheel {
    /// Roll on at the source's last tempo or speed for this long, then stop and wait for the source
    /// to start again.
    For(Seconds),
    /// Roll on until the source returns or says to stop.
    Unlimited,
}

/// How a [`Follower`] follows: the input's delay, and what it does when the source goes silent.
///
/// Start from [`MIDI_CLOCK`](Self::MIDI_CLOCK) or [`TIME_CODE`](Self::TIME_CODE) and change the
/// fields you need.
///
/// # Examples
///
/// An input that stamps each message 2 ms after it was sent:
///
/// ```
/// use tutti_sync::FollowSettings;
/// use tutti_sync::tutti_units::Seconds;
///
/// let mut settings = FollowSettings::TIME_CODE;
/// settings.offset = Seconds::new(0.002);
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct FollowSettings {
    /// How long before its time stamp a message was sent: the input's fixed delay.
    pub offset: Seconds,
    /// What a silent source means.
    pub freewheel: Freewheel,
}

impl FollowSettings {
    /// For MIDI Clock: no offset, and a freewheel of one second, since its stop is a message
    /// and silence is a fault.
    pub const MIDI_CLOCK: Self = Self {
        offset: Seconds::new(0.0),
        freewheel: Freewheel::For(Seconds::new(1.0)),
    };

    /// For a time code: no offset, and a freewheel of a quarter second, since silence is how
    /// a source that sends no stop says it stopped.
    pub const TIME_CODE: Self = Self {
        offset: Seconds::new(0.0),
        freewheel: Freewheel::For(Seconds::new(0.25)),
    };
}

/// What the user asks of an app that is following.
///
/// While an app follows, its play, stop, seek, tempo and loop controls go to
/// [`Follower::intent`], not to the transport.
///
/// See [`Follower::intent`] for an example.
#[derive(Clone, Debug, PartialEq)]
pub enum Intent {
    /// Play: arms again after [`Stop`](Self::Stop). The transport starts with the source.
    Play,
    /// Stop here and follow no start until [`Play`](Self::Play).
    Stop,
    /// Move to a beat. The source is what moves: see [`Ask::Locate`].
    Seek(Beat),
    /// Change the tempo map (the tempo at each beat of the song), which [`Follower::unfollow`]
    /// gives back.
    ///
    /// With a source that states beats the change is not heard while following, since the source
    /// sets the tempo. So an app can show its tempo control as inactive.
    ///
    /// With a source that states a time it is heard at once: the map is what says which beat that
    /// time is.
    Tempo(TempoMap),
    /// Change the loop. It is kept and not heard, as the tempo map is.
    Loop(Option<LoopRegion>),
}

/// What an app that can control the source, as by MIDI Machine Control, should now send it.
///
/// See [`Follower::intent`] for an example.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Ask {
    /// Play.
    Play,
    /// Stop.
    Stop,
    /// Locate to this beat.
    Locate(Beat),
}

/// What [`Follower::intent`] answers: commands for the transport, and a message for the source.
///
/// See [`Follower::intent`] for an example.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Reply {
    /// The commands for the machine.
    pub commands: Commands,
    /// The message now due to the source, if the app sends any.
    pub ask: Option<Ask>,
}

/// Where the follower is with its source: waiting, rolling, freewheeling or stopped by the user.
///
/// See [`Follower::status`] for an example.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Following {
    /// The transport starts when the source does.
    #[default]
    Armed,
    /// The transport rolls with the source.
    Rolling,
    /// The source went silent and the transport rolls on.
    Freewheeling {
        /// When the source was taken for lost.
        since: Instant,
    },
    /// The user stopped: no start is followed until [`Intent::Play`].
    Disarmed,
}

/// A reading of a [`Follower`], for a display.
///
/// See [`Follower::status`] for an example.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Status {
    /// Where it is with its source.
    pub following: Following,
    /// How far the source was ahead of the transport when they were last compared, in seconds at
    /// the source's pace. It is `None` unless rolling, and from a move until the next comparison.
    ///
    /// It is what the readings say. A source that misstates its speed is read on at that speed from
    /// its latest reading, so the transport keeps an offset from it that this does not show. The
    /// offset is the misstatement times the age of a reading: 0.4 ms for 1 % over 40 ms.
    pub error: Option<Seconds>,
    /// The tempo of a source that states beats, if it has given one.
    pub tempo: Option<Bpm>,
    /// The speed of a source that states a time, if it has given one.
    pub speed: Option<PlaybackRate>,
    /// How many times the transport has been moved because it was too far off.
    pub slips: u64,
}

/// Your program's own tempo map and loop, which a follower takes over and gives back.
///
/// Give it with [`Follower::with_app`] when the transport may not have them yet, and read it with
/// [`Follower::app`].
///
/// # Examples
///
/// ```
/// use tutti_sync::{AppTransport, FollowSettings, Follower};
/// use tutti_sync::tutti_timeline::tutti_tempo::TempoMap;
/// use tutti_sync::tutti_units::Bpm;
///
/// let app = AppTransport {
///     tempo_map: TempoMap::constant(Bpm::new(100.0).unwrap()),
///     loop_region: None,
/// };
/// let follower = Follower::new(FollowSettings::MIDI_CLOCK).with_app(app.clone());
/// assert_eq!(follower.app(), Some(&app));
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct AppTransport {
    /// The tempo map: the tempo at each beat of the song.
    pub tempo_map: TempoMap,
    /// The loop, if one is on.
    pub loop_region: Option<LoopRegion>,
}

/// A position the transport is to be brought to while it does not roll.
#[derive(Clone, Copy, Debug)]
struct Halt {
    /// Whether a rolling transport is to be stopped for it.
    stop: bool,
    to: Option<Position>,
}

/// What the events have said of the source.
#[derive(Clone, Copy, Debug, Default)]
struct Source {
    rolling: bool,
    /// The latest reading of its position.
    reading: Option<(Instant, Position)>,
    /// The latest position it stated, rolling or not.
    last: Option<Position>,
    /// It states a time, so the app's tempo map places it, and it runs only while it plays.
    timed: bool,
    tempo: Option<Bpm>,
    speed: Option<PlaybackRate>,
    locked: bool,
    /// Silent since it was last read.
    lost: bool,
    /// Back from a silence and not yet locked: its position is not moved to.
    finding: bool,
}

/// Keeps a transport in time with a source.
///
/// Use it when your program plays along with another device. Once a block, it looks at your
/// [`Transport`] and returns the [`Command`]s that start, stop, move or speed it up to match. Your
/// program gives them to the [`Machine`](tutti_timeline::Machine) that owns the transport.
///
/// Call [`source`](Self::source) with each event of the source's reader, and [`step`](Self::step)
/// once a block. A new follower is *armed*: the transport starts when the source does.
/// [`unfollow`](Self::unfollow) gives your tempo map and loop back.
///
/// While following, write play, stop, seek, tempo and loop through [`intent`](Self::intent), not to
/// the machine.
///
/// # Examples
///
/// A source starts at 100 bpm. Your program's own tempo is 120:
///
/// ```
/// use tutti_sync::{FollowSettings, Follower, Heard, Position, Reading, SourceEvent};
/// use tutti_sync::tutti_timeline::{Machine, PlayState, Transport};
/// use tutti_sync::tutti_timeline::tutti_music::MeterMap;
/// use tutti_sync::tutti_timeline::tutti_tempo::TempoMap;
/// use tutti_sync::tutti_ump::Instant;
/// use tutti_sync::tutti_units::{Beat, Bpm, Frame, SampleRate, Samples};
///
/// let bpm = Bpm::new(100.0).unwrap();
/// let map = TempoMap::constant(Bpm::new(120.0).unwrap());
/// let transport = Transport::new(map, MeterMap::default(), SampleRate::HZ_48000, Samples::new(512));
/// let mut machine = Machine::new(transport);
/// let mut follower = Follower::new(FollowSettings::MIDI_CLOCK);
///
/// // The source's first tick after a Start, at the input's time 1 s.
/// let at = Instant::from_micros(1_000_000);
/// follower.source(SourceEvent::Start { at, position: Position::Song(Beat::ZERO) });
/// let reading = Reading::Song { beat: Some(Beat::ZERO), tempo: Some(bpm) };
/// follower.source(SourceEvent::Timing { at, reading, locked: true });
///
/// // The next block starts at frame 0, which is heard 10 ms after that.
/// let now = Frame::ZERO;
/// let heard = Heard { frame: now, at: Instant::from_micros(1_010_000) };
/// for command in follower.step(machine.transport(), heard, now, Samples::ZERO) {
///     machine.command(command, now)?;
/// }
///
/// // The transport now plays, at the source's tempo.
/// let start = machine.deadline().unwrap();
/// machine.advance(start);
/// assert_eq!(machine.transport().position_at(start).state, PlayState::Playing);
/// assert_eq!(machine.transport().tempo_map().constant_tempo(), Some(bpm));
/// # Ok::<(), tutti_sync::tutti_timeline::CommandError>(())
/// ```
///
/// # How the position is kept
///
/// The transport's beat on a frame is to equal the source's beat at the instant that frame is
/// heard. The difference is closed by the tempo. It is the source's, raised or lowered by up to 2 %
/// by a proportional and integral correction (1 /s and 0.5 /s²), at most every 250 ms once locked
/// and at once before. Past a quarter beat for half a second, the transport is moved.
///
/// # Starting, stopping and looping
///
/// - **Start.** From stopped, the transport starts on the source's start position, so its attack is
///   heard, and catches up. If that would leave it past a quarter beat behind, it starts where the
///   source then is.
/// - **Start while rolling**, or before a stop has taken effect, moves it to where the source is.
///   So does a start of a source that states a time, which has no downbeat to keep.
/// - **Stopped.** A stop pauses on the source's position, a locate moves a stopped transport, and
///   the source's tempo is followed while it gives one.
/// - **Loop.** While the source sets the position, the loop is off.
///
/// # When the source goes silent
///
/// See [`Freewheel`]. Once the freewheel has stopped the transport, the source's ticks alone do not
/// start it again, as many sources send them while stopped. A Start or a Continue does, or a
/// reading of a source that states a time.
///
/// A Stop lost in a silence shorter than the freewheel is not seen.
///
/// # Sources that state a time
///
/// A source that states beats (MIDI Clock) sets the tempo: the transport goes at a constant one,
/// its own.
///
/// One that states a time (a time code) says only where in the song it is, so your own tempo map
/// stays. The beat is the map's beat at that time. From the playhead on, the transport gets that
/// map with [`TempoMap::scaled`](TempoMap::scaled) by the source's speed and the correction.
///
/// Where that would take a tempo of the map out of range, the map is given as it is and the
/// quarter-beat rule keeps the position. A time source runs only while it plays. So a reading of it
/// starts the transport again after the freewheel stopped it, and a freewheel that ends so goes
/// back to the last position it stated.
///
/// A transport that follows is not one to send time code from, since the seconds of the map it has
/// are not those of your song. A program that has to pass time code on passes on what it receives.
///
/// # What has been played stays
///
/// A correction changes the tempo from the frame it takes effect, and leaves the map before the
/// playhead as it was played. So the seconds between two beats already played stay the time that
/// passed between them, and nothing placed by the seconds since a beat moves, such as a clip at
/// recording speed.
///
/// **With a source that states beats**, that is so through stops and moves too. A clip paused and
/// continued goes on where it was, and after a move it is where the beats moved over put it. A move
/// back forgets the tempos from the beat moved to, and they are not replayed. Beats before 0 have
/// the tempo of beat 0, so their time can change.
///
/// **With a source that states a time**, your own map says where each time is. So a move starts
/// from your map again, at the source's speed while it rolls, and a stop goes back to it as it is.
/// A clip then is where your song has it. That includes a pause and continue at the same place: the
/// clip does not go on where it was paused but where the song puts that place. The two differ by as
/// much as the source ran off your song's speed since the clip started, 0.6 s for a minute at 1 %
/// off.
///
/// While armed, your own loop plays on. After a wrap, the loop's start plays at the tempo it had
/// there, until the next correction: up to 250 ms.
///
/// A map does not grow without end. Of the points the corrections added, it keeps the latest 512,
/// 128 s or more of a locked source, and up to 512 for all that is older, or one for each point of
/// your own map that was passed, if those are more. There, two neighbouring
/// stretches become one that takes the same seconds, so no beat outside them moves. A beat inside
/// moves by no more than the source strayed from a steady pace there. Over an hour that is under a
/// millisecond for a clock that jitters by 0.07 %, 2 ms for one that jitters by 0.2 %, and 150 ms
/// for one whose tempo swings between 120 and 180 bpm every minute. The points of your own map
/// stay as they are.
///
/// Read the tempo ahead as [`tempo_at`](TempoMap::tempo_at) the playhead. While a past is
/// kept, the tempo is not constant and [`constant_tempo`](TempoMap::constant_tempo) is `None`. So a
/// node that rests while the tempo is constant, such as a synced LFO or delay, works for as long as
/// the transport plays.
///
/// # Where the commands go
///
/// Commands are placed on the frame the next block starts, plus the graph's output latency and one
/// largest block, which every node can meet. A command cannot be taken back, except for a play,
/// which a stop cancels.
///
/// So while a command has not taken effect, the step gives no correction. After it, the step
/// compares what is in force where its next commands go with what it wants, and gives the
/// difference: a refused command is given again. It reads the transport on that frame
/// ([`Transport::at`]), so the changes queued in it count whether or not the machine has been
/// [advanced](tutti_timeline::Machine::advance) to them.
///
/// # Memory
///
/// [`source`](Self::source) does not allocate. [`step`](Self::step) allocates when it makes a tempo
/// map, and once to keep yours.
#[derive(Clone, Debug)]
pub struct Follower {
    settings: FollowSettings,
    source: Source,
    following: Following,
    /// The freewheel stopped the transport: only a start is followed.
    waits_for_start: bool,
    /// A start to act on, with the source's start position.
    start: Option<Position>,
    halt: Option<Halt>,
    /// The app's tempo map changed under a source that states a time.
    remap: bool,
    /// An event has changed what is wanted: act though a command is pending.
    fresh: bool,
    kept: Option<AppTransport>,
    /// What corrections have left of the map's past.
    past: Past,
    /// Whether a tempo map of this follower's has gone to the transport.
    paced: bool,
    /// Whether the source has owned the position, which turns the loop off.
    took_position: bool,
    /// The frame of the latest commands, and whether the transport rolls after them.
    issued: Option<Frame>,
    will_roll: bool,
    next_block: Frame,
    trim: Trim,
    /// The frame of the last correction.
    corrected: Option<Frame>,
    /// Since when the error has been past the slip limit.
    over: Option<Instant>,
    error: Option<f64>,
    slips: u64,
}

impl Follower {
    /// Creates an armed follower: the transport starts when the source does.
    ///
    /// If a reading already says the source rolls, the next [`step`](Self::step) starts it.
    ///
    /// See [`Follower`] for an example.
    #[must_use]
    pub fn new(settings: FollowSettings) -> Self {
        Self {
            settings,
            source: Source::default(),
            following: Following::Armed,
            waits_for_start: false,
            start: None,
            halt: None,
            remap: false,
            fresh: false,
            kept: None,
            past: Past::default(),
            paced: false,
            took_position: false,
            issued: None,
            will_roll: false,
            next_block: Frame::ZERO,
            trim: Trim::default(),
            corrected: None,
            over: None,
            error: None,
            slips: 0,
        }
    }

    /// Takes an event of the source.
    ///
    /// What it asks of the transport comes from the next [`step`](Self::step).
    ///
    /// See [`Follower`] for an example.
    pub fn source(&mut self, event: SourceEvent) {
        let rolled = matches!(
            self.following,
            Following::Rolling | Following::Freewheeling { .. }
        );
        match event {
            SourceEvent::Start { at, position } => {
                self.source.states(position);
                self.source.rolling = true;
                self.source.reading = Some((at, position));
                self.source.lost = false;
                self.waits_for_start = false;
                if self.following != Following::Disarmed {
                    self.following = Following::Rolling;
                    self.start = Some(position);
                    self.halt = None;
                    self.fresh = true;
                }
            }
            SourceEvent::Timing {
                at,
                reading,
                locked,
            } => {
                let position = match reading {
                    Reading::Song { beat, tempo } => {
                        self.source.timed = false;
                        self.source.tempo = tempo.or(self.source.tempo);
                        beat.map(Position::Song)
                    }
                    Reading::Time { time, speed } => {
                        self.source.timed = true;
                        self.source.speed = speed.or(self.source.speed);
                        time.map(Position::Time)
                    }
                };
                self.source.locked = locked;
                if let Some(position) = position {
                    self.source.states(position);
                    self.source.rolling = true;
                    self.source.reading = Some((at, position));
                    self.source.lost = false;
                    // A time is stated only while it plays; a beat may be a clock sent
                    // while stopped, after a Stop that was not heard.
                    if self.source.timed {
                        self.waits_for_start = false;
                    }
                    if matches!(self.following, Following::Freewheeling { .. }) {
                        self.following = Following::Rolling;
                    }
                }
                if locked {
                    self.source.finding = false;
                }
            }
            SourceEvent::Stop { position, .. } => {
                if let Some(position) = position {
                    self.source.states(position);
                }
                self.source.rolling = false;
                self.source.lost = false;
                self.source.reading = None;
                self.waits_for_start = false;
                if rolled {
                    self.following = Following::Armed;
                    self.start = None;
                    self.halt = Some(Halt {
                        stop: true,
                        to: position,
                    });
                    self.fresh = true;
                } else if self.following == Following::Armed && position.is_some() {
                    let stop = self.halt.is_some_and(|halt| halt.stop);
                    self.halt = Some(Halt { stop, to: position });
                    self.fresh = true;
                }
            }
            SourceEvent::Locate { position } => {
                self.source.states(position);
                if self.following == Following::Armed && (!self.source.rolling || self.source.lost)
                {
                    self.source.rolling = false;
                    self.source.reading = None;
                    let stop = self.halt.is_some_and(|halt| halt.stop);
                    self.halt = Some(Halt {
                        stop,
                        to: Some(position),
                    });
                    self.fresh = true;
                }
            }
            SourceEvent::Lost { at } => {
                if self.source.rolling {
                    self.source.lost = true;
                    self.source.finding = true;
                    if self.following == Following::Rolling {
                        self.following = Following::Freewheeling { since: at };
                        self.fresh = true;
                    }
                }
            }
        }
    }

    /// Returns the commands that bring `transport` to the source.
    ///
    /// Call it once a block. `heard` lines up the audio clock with the input's, `next_block` is the
    /// first frame not yet rendered and `latency` the graph's output latency.
    ///
    /// # Examples
    ///
    /// A source that is not playing is moved to the third bar, and the stopped transport goes with
    /// it:
    ///
    /// ```
    /// use tutti_sync::{FollowSettings, Follower, Heard, Position, SourceEvent};
    /// use tutti_sync::tutti_timeline::{Machine, Transport};
    /// use tutti_sync::tutti_timeline::tutti_music::MeterMap;
    /// use tutti_sync::tutti_timeline::tutti_tempo::TempoMap;
    /// use tutti_sync::tutti_ump::Instant;
    /// use tutti_sync::tutti_units::{Beat, Bpm, Frame, SampleRate, Samples};
    ///
    /// let map = TempoMap::constant(Bpm::new(120.0).unwrap());
    /// let transport = Transport::new(map, MeterMap::default(), SampleRate::HZ_48000, Samples::new(512));
    /// let mut machine = Machine::new(transport);
    /// let mut follower = Follower::new(FollowSettings::MIDI_CLOCK);
    ///
    /// // Two bars of four beats in.
    /// follower.source(SourceEvent::Locate { position: Position::Song(Beat::new(8.0)) });
    ///
    /// let now = Frame::ZERO;
    /// let heard = Heard { frame: now, at: Instant::from_micros(1_000_000) };
    /// for command in follower.step(machine.transport(), heard, now, Samples::ZERO) {
    ///     machine.command(command, now)?;
    /// }
    /// let due = machine.deadline().unwrap();
    /// machine.advance(due);
    /// assert_eq!(machine.transport().position_at(due).beat, Beat::new(8.0));
    /// # Ok::<(), tutti_sync::tutti_timeline::CommandError>(())
    /// ```
    pub fn step(
        &mut self,
        transport: &Transport,
        heard: Heard,
        next_block: Frame,
        latency: Samples,
    ) -> Commands {
        self.next_block = next_block;
        let target = next_block + latency + transport.max_block();
        // A change queued in the snapshot is in force from its own frame, advanced to or not:
        // `moving_now` is what is in force as this block starts, `transport` what will be where
        // this step's commands go.
        let moving_now = matches!(
            transport.at(next_block).playback(),
            Playback::Playing { .. }
        );
        let transport = transport.at(target);
        let kept = self.take_kept(transport);
        let map = &kept.tempo_map;
        let rate = transport.sample_rate().get();
        // The instant the frame `target` is heard, less the instant `since`, in seconds.
        let until_heard = |since: Instant| {
            let ahead = target.get() as f64 - heard.frame.get() as f64;
            seconds_between(since, heard.at) + ahead / rate
        };
        let pending = self.issued.is_some_and(|frame| next_block <= frame);
        let fresh = core::mem::take(&mut self.fresh);
        let rolls = if pending {
            self.will_roll
        } else {
            matches!(transport.playback(), Playback::Playing { .. })
        };
        let at = At::Frame(target);
        let mut position: ArrayVec<Command, 2> = ArrayVec::new();
        let mut tempo = None;
        let mut will_roll = rolls;

        if let Following::Freewheeling { since } = self.following
            && let Freewheel::For(time) = self.settings.freewheel
            && until_heard(since) >= time.get()
        {
            self.following = Following::Armed;
            self.waits_for_start = true;
            // A time source's freewheel ran past where it stopped: go back there.
            let to = self.source.last.filter(|_| self.source.timed);
            self.halt = Some(Halt { stop: true, to });
        }
        if self.following == Following::Armed
            && self.source.rolling
            && !self.source.lost
            && !self.waits_for_start
            && self.source.reading.is_some()
        {
            self.following = Following::Rolling;
            self.halt = None;
        }

        let remapped = core::mem::take(&mut self.remap);
        if remapped {
            // The source's place is another beat now: move there.
            match self.following {
                Following::Rolling => self.start = self.start.or(self.source.last),
                Following::Armed
                    if self.halt.is_none() && (!self.source.rolling || self.source.lost) =>
                {
                    self.halt = Some(Halt {
                        stop: false,
                        to: self.source.last,
                    });
                }
                Following::Armed | Following::Freewheeling { .. } | Following::Disarmed => {}
            }
        }

        // Where the source is when `target` is heard.
        let source_at = self.source.reading.map(|(read, position)| {
            let since = until_heard(read) + self.settings.offset.get();
            match position {
                Position::Song(beat) => {
                    let bpm = self
                        .source
                        .tempo
                        .unwrap_or_else(|| transport.position_at(target).tempo);
                    Position::Song(Beat::new(beat.get() + since * bpm.get() / 60.0))
                }
                Position::Time(time) => {
                    let speed = self.source.speed.unwrap_or(PlaybackRate::UNITY);
                    Position::Time(Seconds::new(time.get() + since * speed.get()))
                }
            }
        });
        let source_beat = source_at.map(|position| beat_of(map, position));
        let stopped_on = |beat: Beat| {
            !pending
                && matches!(transport.playback(), Playback::Stopped { beat: here }
                    if (here.get() - beat.get()).abs() < 1e-9)
        };
        let seek = |to: Beat| Command::Seek { to, at };

        match self.following {
            Following::Rolling => {
                let joins = !rolls && !pending && !self.source.lost;
                if let Some(to) = self.start.take() {
                    if let Some(source) = source_beat {
                        // A stopped transport can start where the source did, if it is not
                        // then too far behind. One whose stop has not taken effect is still
                        // moving: a loop wrap's Stop and Start may fall on two steps.
                        let moving = rolls || moving_now;
                        let from = beat_of(map, to);
                        let to = if moving
                            || self.source.timed
                            || source.get() - from.get() > SLIP_BEATS
                        {
                            source
                        } else {
                            from
                        };
                        if rolls || !stopped_on(to) {
                            position.push(seek(to));
                        }
                        if !rolls {
                            position.push(Command::Play { at });
                        }
                        will_roll = true;
                        self.restart(target);
                    }
                } else if joins {
                    if let Some(to) = source_beat {
                        position.push(seek(to));
                        position.push(Command::Play { at });
                        will_roll = true;
                        self.restart(target);
                    }
                } else if !pending
                    && !self.source.lost
                    && let Some(source) = source_beat
                    && let Some((ahead, error)) = source_at.and_then(|at| {
                        let here = transport.position_at(target).beat;
                        self.source.lead(map, at, here)
                    })
                {
                    self.error = Some(error);
                    if ahead.abs() > SLIP_BEATS && !self.source.finding {
                        let since = *self.over.get_or_insert(heard.at);
                        if seconds_between(since, heard.at) >= SLIP_SECONDS {
                            position.push(seek(source));
                            self.slips = self.slips.saturating_add(1);
                            self.restart(target);
                        }
                    } else {
                        self.over = None;
                    }
                    let elapsed = self.corrected.map_or(INTERVAL, |last| {
                        (target.get() as f64 - last.get() as f64) / rate
                    });
                    // Half a frame of slack keeps a period that is a whole number of blocks.
                    let due = !self.source.locked || elapsed >= INTERVAL - 0.5 / rate;
                    if position.is_empty() && due {
                        let raise = self.trim.update(error, elapsed.min(INTERVAL));
                        tempo = self.source.pace(map, raise, true);
                        self.corrected = Some(target);
                    }
                }
                if !position.is_empty() {
                    tempo = self.source.pace(map, 0.0, true);
                }
            }
            Following::Freewheeling { .. } => {
                if !rolls && !pending {
                    position.push(Command::Play { at });
                    will_roll = true;
                }
                if remapped && let Some(source) = source_beat {
                    position.push(seek(source));
                    self.restart(target);
                }
                // At the source's tempo or speed, without the correction.
                if fresh || !pending {
                    tempo = self.source.pace(map, 0.0, true);
                    self.trim.reset();
                }
            }
            Following::Armed | Following::Disarmed => {
                if let Some(halt) = self.halt
                    && (fresh || !pending)
                {
                    if rolls && halt.stop {
                        position.push(Command::Stop {
                            at,
                            mode: StopMode::Pause,
                        });
                        will_roll = false;
                        self.restart(target);
                    }
                    let to = halt.to.map(|to| beat_of(map, to));
                    if let Some(beat) = to
                        && !will_roll
                        && !stopped_on(beat)
                    {
                        position.push(seek(beat));
                    }
                    // Done once it is seen to be so, or if it asks nothing of a transport the
                    // app has rolling.
                    if position.is_empty() && !pending {
                        self.halt = None;
                    }
                }
                if !pending {
                    let elapsed = self.corrected.map_or(INTERVAL, |last| {
                        (target.get() as f64 - last.get() as f64) / rate
                    });
                    if !self.source.locked || elapsed >= INTERVAL - 0.5 / rate {
                        tempo = self.source.pace(map, 0.0, false);
                        self.corrected = Some(target);
                    }
                }
            }
        }

        let seek_to = position.iter().find_map(|command| match command {
            Command::Seek { to, .. } => Some(*to),
            _ => None,
        });
        // A move back would play again the tempos corrections gave the first time.
        if seek_to.is_some() && tempo.is_none() && self.paced {
            let here = transport.position_at(target).tempo;
            tempo = self
                .source
                .pace(map, 0.0, will_roll)
                .or_else(|| Some(TempoMap::constant(here)));
        }

        let mut commands = Commands::new();
        let took = !position.is_empty();
        let newly = took && !self.took_position;
        self.took_position |= took;
        if transport.loop_region().is_some() && (newly || (self.took_position && !pending)) {
            commands.push(Command::Loop { region: None, at });
        }
        // Where the transport is when these commands take effect.
        let playhead = seek_to.unwrap_or_else(|| transport.position_at(target).beat);
        let playhead = Beat::new(playhead.get().max(0.0));
        // A time source says where a time is by the app's map, so a move or a stop goes back to
        // that map whole. A source that states beats says nothing of the past, which stays.
        let starts_anew = self.source.timed && (seek_to.is_some() || !rolls);
        let compare_from = if starts_anew { Beat::ZERO } else { playhead };
        if let Some(next) = tempo
            && !is_near(transport.tempo_map(), &next, compare_from)
        {
            let map = if starts_anew {
                self.past.clear();
                Some(next)
            } else {
                self.past.join(transport.tempo_map(), playhead, &next)
            };
            if let Some(map) = map {
                self.paced = true;
                commands.push(Command::Tempo { map, at });
            }
        }
        commands.extend(position);
        if !commands.is_empty() {
            self.issued = Some(target);
            self.will_roll = will_roll;
        }
        self.kept = Some(kept);
        commands
    }

    /// Takes what the user asks while following.
    ///
    /// `next_block` is the first frame not yet rendered. The [`Reply`] has the commands for the
    /// transport, and what to [`Ask`] of the source if your program can control it.
    ///
    /// # Examples
    ///
    /// The source has not started yet:
    ///
    /// ```
    /// use tutti_sync::{Ask, FollowSettings, Follower, Following, Intent};
    /// use tutti_sync::tutti_timeline::Transport;
    /// use tutti_sync::tutti_timeline::tutti_music::MeterMap;
    /// use tutti_sync::tutti_timeline::tutti_tempo::TempoMap;
    /// use tutti_sync::tutti_units::{Beat, Bpm, Frame, SampleRate, Samples};
    ///
    /// let map = TempoMap::constant(Bpm::new(120.0).unwrap());
    /// let transport = Transport::new(map, MeterMap::default(), SampleRate::HZ_48000, Samples::new(512));
    /// let mut follower = Follower::new(FollowSettings::MIDI_CLOCK);
    ///
    /// // Play: it is the source that has to start.
    /// let reply = follower.intent(Intent::Play, &transport, Frame::ZERO);
    /// assert_eq!(reply.ask, Some(Ask::Play));
    ///
    /// // Seek: it is the source that has to move.
    /// let reply = follower.intent(Intent::Seek(Beat::new(8.0)), &transport, Frame::ZERO);
    /// assert_eq!(reply.ask, Some(Ask::Locate(Beat::new(8.0))));
    ///
    /// // Stop: no start of the source is followed until the next Play.
    /// let reply = follower.intent(Intent::Stop, &transport, Frame::ZERO);
    /// assert_eq!(reply.ask, Some(Ask::Stop));
    /// assert_eq!(follower.status().following, Following::Disarmed);
    /// ```
    pub fn intent(&mut self, intent: Intent, transport: &Transport, next_block: Frame) -> Reply {
        let transport = transport.at(next_block);
        let mut kept = self.take_kept(transport);
        let mut reply = Reply::default();
        match intent {
            Intent::Tempo(map) => {
                kept.tempo_map = map;
                if self.source.timed {
                    self.remap = true;
                    self.fresh = true;
                }
            }
            Intent::Loop(region) => kept.loop_region = region,
            Intent::Seek(beat) => reply.ask = Some(Ask::Locate(beat)),
            Intent::Play => {
                if self.following == Following::Disarmed {
                    self.following = Following::Armed;
                    self.halt = None;
                }
                let joins = self.source.rolling && !self.source.lost && !self.waits_for_start;
                if self.following == Following::Armed && !joins {
                    reply.ask = Some(Ask::Play);
                }
            }
            Intent::Stop => {
                let pending = self.issued.filter(|&frame| next_block <= frame);
                let rolls = match pending {
                    Some(_) => self.will_roll,
                    None => matches!(transport.playback(), Playback::Playing { .. }),
                };
                self.following = Following::Disarmed;
                self.start = None;
                self.halt = None;
                self.over = None;
                self.error = None;
                self.trim.reset();
                if rolls {
                    // At once: a stop cancels a start that is still pending.
                    reply.commands.push(Command::Stop {
                        at: At::NextBlock,
                        mode: StopMode::Pause,
                    });
                    self.issued = Some(pending.unwrap_or(next_block));
                    self.will_roll = false;
                    self.halt = Some(Halt {
                        stop: true,
                        to: None,
                    });
                }
                reply.ask = Some(Ask::Stop);
            }
        }
        self.kept = Some(kept);
        reply
    }

    /// Tells the follower your program's tempo map and loop.
    ///
    /// Without this it takes them from the transport at its first [`step`](Self::step) or
    /// [`intent`](Self::intent). That is wrong if the transport does not have them yet: a command
    /// of yours is still waiting, or an earlier follower's [`unfollow`](Self::unfollow) has not
    /// taken effect.
    ///
    /// # Examples
    ///
    /// The tempo of an earlier follower goes on to the next:
    ///
    /// ```
    /// use tutti_sync::{AppTransport, FollowSettings, Follower};
    /// use tutti_sync::tutti_timeline::Command;
    /// use tutti_sync::tutti_timeline::tutti_tempo::TempoMap;
    /// use tutti_sync::tutti_units::Bpm;
    ///
    /// let app = AppTransport {
    ///     tempo_map: TempoMap::constant(Bpm::new(100.0).unwrap()),
    ///     loop_region: None,
    /// };
    /// let first = Follower::new(FollowSettings::MIDI_CLOCK).with_app(app.clone());
    /// let kept = first.app().cloned().unwrap();
    /// let restore = first.unfollow();
    /// assert!(matches!(&restore[0], Command::Tempo { map, .. } if *map == app.tempo_map));
    ///
    /// // The transport has not taken `restore` yet, so say what it says.
    /// let second = Follower::new(FollowSettings::MIDI_CLOCK).with_app(kept);
    /// assert_eq!(second.app(), Some(&app));
    /// ```
    #[must_use]
    pub fn with_app(mut self, app: AppTransport) -> Self {
        self.kept = Some(app);
        self
    }

    /// Returns your program's tempo map and loop, with the edits made while following: what
    /// [`unfollow`](Self::unfollow) gives back. `None` until the follower has been told them or
    /// has looked at the transport.
    ///
    /// See [`with_app`](Self::with_app) for an example.
    #[must_use]
    pub fn app(&self) -> Option<&AppTransport> {
        self.kept.as_ref()
    }

    /// Returns your program's tempo map: the one [`unfollow`](Self::unfollow) gives back, with the
    /// edits made while following.
    ///
    /// While following, `transport` has another map, at the source's tempo or speed. So work out
    /// from this one whatever you tell the source about a beat. Before the follower has given the
    /// transport a map, it is `transport`'s own.
    ///
    /// # Examples
    ///
    /// A tempo change while following is kept, though it is not yet heard:
    ///
    /// ```
    /// use tutti_sync::{FollowSettings, Follower, Intent};
    /// use tutti_sync::tutti_timeline::Transport;
    /// use tutti_sync::tutti_timeline::tutti_music::MeterMap;
    /// use tutti_sync::tutti_timeline::tutti_tempo::TempoMap;
    /// use tutti_sync::tutti_units::{Bpm, Frame, SampleRate, Samples};
    ///
    /// let old = TempoMap::constant(Bpm::new(120.0).unwrap());
    /// let transport =
    ///     Transport::new(old, MeterMap::default(), SampleRate::HZ_48000, Samples::new(512));
    /// let mut follower = Follower::new(FollowSettings::MIDI_CLOCK);
    ///
    /// let new = Bpm::new(90.0).unwrap();
    /// follower.intent(Intent::Tempo(TempoMap::constant(new)), &transport, Frame::ZERO);
    /// assert_eq!(follower.app_tempo_map(&transport).constant_tempo(), Some(new));
    /// ```
    #[must_use]
    pub fn app_tempo_map<'a>(&'a self, transport: &'a Transport) -> &'a TempoMap {
        self.kept
            .as_ref()
            .map_or_else(|| transport.tempo_map(), |kept| &kept.tempo_map)
    }

    /// Stops following and returns the commands that give your program its tempo map and loop back.
    ///
    /// They include the edits made while following. The transport rolls on or stays stopped, as it
    /// is. Your map goes back whole, its past included, so what is placed by the seconds since a
    /// beat moves once here.
    ///
    /// # Examples
    ///
    /// A follower that never looked at the transport, and was not told, has nothing to give back:
    ///
    /// ```
    /// use tutti_sync::{FollowSettings, Follower, Intent};
    /// use tutti_sync::tutti_timeline::Transport;
    /// use tutti_sync::tutti_timeline::tutti_music::MeterMap;
    /// use tutti_sync::tutti_timeline::tutti_tempo::TempoMap;
    /// use tutti_sync::tutti_units::{Bpm, Frame, SampleRate, Samples};
    ///
    /// assert!(Follower::new(FollowSettings::MIDI_CLOCK).unfollow().is_empty());
    ///
    /// let map = TempoMap::constant(Bpm::new(120.0).unwrap());
    /// let transport =
    ///     Transport::new(map, MeterMap::default(), SampleRate::HZ_48000, Samples::new(512));
    /// let mut follower = Follower::new(FollowSettings::MIDI_CLOCK);
    /// follower.intent(Intent::Loop(None), &transport, Frame::ZERO);
    /// // The tempo map and the loop.
    /// assert_eq!(follower.unfollow().len(), 2);
    /// ```
    #[must_use]
    pub fn unfollow(self) -> Commands {
        let mut commands = Commands::new();
        let Some(kept) = self.kept else {
            return commands;
        };
        // Not before a command already given, which would undo this.
        let at = match self.issued {
            Some(frame) if frame > self.next_block => At::Frame(frame),
            _ => At::NextBlock,
        };
        commands.push(Command::Tempo {
            map: kept.tempo_map,
            at,
        });
        commands.push(Command::Loop {
            region: kept.loop_region,
            at,
        });
        commands
    }

    /// Returns what the follower is doing now.
    ///
    /// # Examples
    ///
    /// A source that goes silent while it plays:
    ///
    /// ```
    /// use tutti_sync::{FollowSettings, Follower, Following, Position, SourceEvent};
    /// use tutti_sync::tutti_ump::Instant;
    /// use tutti_sync::tutti_units::Beat;
    ///
    /// let mut follower = Follower::new(FollowSettings::MIDI_CLOCK);
    /// assert_eq!(follower.status().following, Following::Armed);
    ///
    /// let at = Instant::from_micros(0);
    /// follower.source(SourceEvent::Start { at, position: Position::Song(Beat::ZERO) });
    /// assert_eq!(follower.status().following, Following::Rolling);
    ///
    /// let since = Instant::from_micros(500_000);
    /// follower.source(SourceEvent::Lost { at: since });
    /// assert_eq!(follower.status().following, Following::Freewheeling { since });
    /// // The freewheel of MIDI Clock is one second.
    /// assert_eq!(follower.deadline(), Some(Instant::from_micros(1_500_000)));
    /// ```
    #[must_use]
    pub fn status(&self) -> Status {
        Status {
            following: self.following,
            error: self
                .error
                .filter(|_| self.following == Following::Rolling)
                .map(Seconds::new),
            tempo: self.source.tempo.filter(|_| !self.source.timed),
            speed: self.source.speed.filter(|_| self.source.timed),
            slips: self.slips,
        }
    }

    /// Returns when the freewheel ends, by the input's clock, or `None` when nothing waits on time.
    ///
    /// The [`step`](Self::step) whose frame is heard then stops the transport. See
    /// [`status`](Self::status) for an example.
    #[must_use]
    pub fn deadline(&self) -> Option<Instant> {
        let Following::Freewheeling { since } = self.following else {
            return None;
        };
        let Freewheel::For(time) = self.settings.freewheel else {
            return None;
        };
        since.checked_add(Duration::try_from_secs_f64(time.get()).ok()?)
    }

    /// Takes out what the app had, reading it from `transport` the first time. The caller puts
    /// it back.
    fn take_kept(&mut self, transport: &Transport) -> AppTransport {
        self.kept.take().unwrap_or_else(|| AppTransport {
            tempo_map: transport.tempo_map().clone(),
            loop_region: transport.loop_region(),
        })
    }

    /// Starts the correction anew from a move on `frame`.
    fn restart(&mut self, frame: Frame) {
        self.trim.reset();
        self.over = None;
        self.error = None;
        self.corrected = Some(frame);
    }
}

impl Source {
    /// Takes note of a position it stated, and so of which kind of source it is.
    fn states(&mut self, position: Position) {
        self.last = Some(position);
        self.timed = matches!(position, Position::Time(_));
    }

    /// How far this source, at `position`, is ahead of the beat `here`: in beats, and in
    /// seconds at its pace. `None` while it has given no tempo.
    fn lead(&self, map: &TempoMap, position: Position, here: Beat) -> Option<(f64, f64)> {
        let ahead = beat_of(map, position).get() - here.get();
        let seconds = match position {
            Position::Song(_) => ahead * 60.0 / self.tempo?.get(),
            Position::Time(time) => {
                let speed = self.speed.unwrap_or(PlaybackRate::UNITY);
                (time.get() - map.seconds_at(here).get()) / speed.get()
            }
        };
        Some((ahead, seconds))
    }

    /// The tempo map that carries the transport at this source's pace, raised by the fraction
    /// `raise`, or `None` while the source has given no tempo.
    ///
    /// For a time source that is the app's `map`, at the source's speed while it rolls. A
    /// speed that takes a tempo of the map out of range leaves the map as it is, and the slip
    /// rule keeps the position.
    fn pace(&self, map: &TempoMap, raise: f64, rolling: bool) -> Option<TempoMap> {
        if self.timed {
            let speed = self.speed.unwrap_or(PlaybackRate::UNITY).get();
            let factor = if rolling { speed * (1.0 + raise) } else { 1.0 };
            let scaled = map.scaled(PlaybackRate::clamped(factor));
            Some(scaled.unwrap_or_else(|_| map.clone()))
        } else {
            let tempo = Bpm::new(self.tempo?.get() * (1.0 + raise))?;
            Some(TempoMap::constant(tempo))
        }
    }
}

/// The beat of `position`, by the app's `map` for a time.
fn beat_of(map: &TempoMap, position: Position) -> Beat {
    match position {
        Position::Song(beat) => beat,
        Position::Time(time) => map.beat_at_seconds(time),
    }
}

/// `later - earlier` in seconds, negative if `later` is before.
fn seconds_between(earlier: Instant, later: Instant) -> f64 {
    let (earlier, later) = (earlier.as_micros(), later.as_micros());
    let micros = if later >= earlier {
        (later - earlier) as f64
    } else {
        -((earlier - later) as f64)
    };
    micros * 1e-6
}
