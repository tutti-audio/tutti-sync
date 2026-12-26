use crate::event::{Position, Reading, SourceEvent};
use crate::trim::Trim;
use arrayvec::ArrayVec;
use core::time::Duration;
use tutti_timeline::tutti_tempo::{TempoMap, Transition};
use tutti_timeline::{At, Command, LoopRegion, Playback, StopMode, Transport};
use tutti_ump::Instant;
use tutti_units::{Beat, Bpm, Frame, PlaybackRate, Samples, Seconds};

/// The time between two tempo corrections of a locked source, in seconds.
const INTERVAL: f64 = 0.25;
/// The position error past which the transport is moved and not trimmed, in beats.
const SLIP_BEATS: f64 = 0.25;
/// How long the error must stay past [`SLIP_BEATS`], in seconds of [`Heard::at`].
const SLIP_SECONDS: f64 = 0.5;
/// The least change of tempo worth a command, in beats per minute.
const TEMPO_STEP: f64 = 0.01;

/// The commands of one call, in the order to give them to the
/// [`Machine`](tutti_timeline::Machine).
pub type Commands = ArrayVec<Command, 4>;

/// One reading of the audio clock against the input's: the frame `frame` is heard at `at`.
///
/// The caller takes it from its block clock and its output's latency, smoothed: the follower
/// does not filter it, so it should be good to about a millisecond.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Heard {
    /// A frame of the graph's output.
    pub frame: Frame,
    /// The instant of the input's clock at which that frame is heard.
    pub at: Instant,
}

/// What the transport does when a rolling source goes silent.
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Freewheel {
    /// Roll on at the source's last tempo or speed for this long, then stop and wait for the source to
    /// start again.
    For(Seconds),
    /// Roll on until the source returns or says to stop.
    Unlimited,
}

/// How a [`Follower`] follows.
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct FollowSettings {
    /// How long before its stamp a message was sent: the input's fixed delay.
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
#[derive(Clone, Debug, PartialEq)]
pub enum Intent {
    /// Play: arms again after [`Stop`](Self::Stop). The transport starts with the source.
    Play,
    /// Stop here and follow no start until [`Play`](Self::Play).
    Stop,
    /// Move to a beat. The source is what moves: see [`Ask::Locate`].
    Seek(Beat),
    /// Change the tempo map, which [`Follower::unfollow`] gives back. With a source that
    /// states beats it is not heard while following, since the source sets the tempo, so an
    /// app can show its tempo control as inactive. With one that states a time it is heard at
    /// once: the map is what says which beat that time is.
    Tempo(TempoMap),
    /// Change the loop. It is kept and not heard, as the tempo map is.
    Loop(Option<LoopRegion>),
}

/// What an app that controls the source, as by MIDI Machine Control, should now send it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Ask {
    /// Play.
    Play,
    /// Stop.
    Stop,
    /// Locate to this beat.
    Locate(Beat),
}

/// What [`Follower::intent`] answers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Reply {
    /// The commands for the machine.
    pub commands: Commands,
    /// The message now due to the source, if the app sends any.
    pub ask: Option<Ask>,
}

/// Where the follower is with its source.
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

/// A reading of a [`Follower`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Status {
    /// Where it is with its source.
    pub following: Following,
    /// How far the source was ahead of the transport when they were last compared, in seconds
    /// at the source's pace; `None` unless rolling, and from a move until the next comparison.
    ///
    /// It is what the readings say. A source that misstates its speed is read on at that
    /// speed from its latest reading, so the transport keeps an offset from it that this does
    /// not show: the misstatement times the age of a reading, 0.4 ms for 1 % over 40 ms.
    pub error: Option<Seconds>,
    /// The tempo of a source that states beats, if it has given one.
    pub tempo: Option<Bpm>,
    /// The speed of a source that states a time, if it has given one.
    pub speed: Option<PlaybackRate>,
    /// How many times the transport has been moved because it was too far off.
    pub slips: u64,
}

/// What the app had, to give back.
#[derive(Clone, Debug)]
struct Kept {
    tempo: TempoMap,
    loop_region: Option<LoopRegion>,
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

/// Makes the commands that keep a transport with a source.
///
/// It reads a [`Transport`] snapshot and returns [`Command`]s; the owner of the
/// [`Machine`](tutti_timeline::Machine) gives it them. Making one arms it: the transport starts
/// when the source does, or on the next [`step`](Self::step) if a reading says it already
/// rolls. [`unfollow`](Self::unfollow) gives the app's tempo map and loop back.
///
/// Call [`source`](Self::source) with each event of the source's reader, and
/// [`step`](Self::step) once a block. Commands are placed on the frame the next block starts,
/// plus the graph's output latency and one largest block, which every node can meet. A command
/// cannot be taken back, but for a play, which a stop cancels, so while one has not taken effect
/// the step gives no correction, and after it the step compares what is in force where its next
/// commands go with what it wants and gives the difference: a refused command is given again. It
/// reads the snapshot on that frame ([`Transport::at`]), so the changes queued in it count
/// whether or not the machine has been [advanced](tutti_timeline::Machine::advance) to them.
///
/// - **Position.** The transport's beat on a frame is to equal the source's beat at the instant
///   that frame is heard. The difference is closed by the tempo: the source's, raised by up to
///   2 % by a proportional and integral correction (1 /s and 0.5 /s²), at most every 250 ms
///   once locked and at once before. Past a quarter beat for half a second, the transport is
///   moved.
/// - **Start.** From stopped, the transport starts on the source's start position, so its
///   attack is heard, and catches up; if that would leave it past a quarter beat behind, it
///   starts where the source then is. A Start while rolling, or before a stop has taken
///   effect, moves it to where the source is, and so does one of a source that states a time,
///   which has no downbeat to keep.
/// - **Stopped.** A stop pauses on the source's position, a locate moves a stopped transport,
///   and the source's tempo is followed while it gives one.
/// - **Loop.** While the source owns the position, the loop is off.
/// - **Silence.** See [`Freewheel`]. Once the freewheel has stopped the transport, the
///   source's ticks alone do not start it again, as many sources send them while stopped: a
///   Start or a Continue does, or a reading of a source that states a time. A Stop lost in a silence shorter than the freewheel is not seen.
///
/// A transport that follows is not one to send time code from, since the seconds of the map it
/// publishes are not those of the app's song: an app that has to pass time code on passes on
/// what it receives.
///
/// # Sources that state a time
///
/// A source that states beats (MIDI Clock) sets the tempo: the transport gets a constant map
/// at it. One that states a time (a time code) says only where in the song it is, so the app's
/// own tempo map stays: the beat is the map's beat at that time, and what is published is that
/// map with [`TempoMap::scaled`](TempoMap::scaled) by the source's speed and the correction.
/// Where that would take a tempo of the map out of range, the map is published as it is and
/// the slip rule keeps the position. A time source runs only while it plays, so a reading of it
/// starts the transport again after the freewheel stopped it, and a freewheel that ends so
/// goes back to the last position it stated.
///
/// The app writes play, stop, seek, tempo and loop through [`intent`](Self::intent) while
/// following, not to the machine. [`source`](Self::source) does not allocate;
/// [`step`](Self::step) allocates when it makes a tempo map, and once to keep the app's.
///
/// # Examples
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
/// // The source's first clock after a Start, at the input's time 1 s.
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
/// let start = machine.deadline().unwrap();
/// machine.advance(start);
/// assert_eq!(machine.transport().position_at(start).state, PlayState::Playing);
/// assert_eq!(machine.transport().tempo_map().constant_tempo(), Some(bpm));
/// # Ok::<(), tutti_sync::tutti_timeline::CommandError>(())
/// ```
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
    kept: Option<Kept>,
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
    /// Creates an armed follower.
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

    /// Takes an event of the source. What it asks of the transport comes from the next
    /// [`step`](Self::step).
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
    /// `heard` places the audio clock against the input's, `next_block` is the first frame not
    /// yet rendered and `latency` the graph's output latency.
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
        let map = &kept.tempo;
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

        let mut commands = Commands::new();
        let took = !position.is_empty();
        let newly = took && !self.took_position;
        self.took_position |= took;
        if transport.loop_region().is_some() && (newly || (self.took_position && !pending)) {
            commands.push(Command::Loop { region: None, at });
        }
        if let Some(map) = tempo
            && !is_near(transport.tempo_map(), &map)
        {
            commands.push(Command::Tempo { map, at });
        }
        commands.extend(position);
        if !commands.is_empty() {
            self.issued = Some(target);
            self.will_roll = will_roll;
        }
        self.kept = Some(kept);
        commands
    }

    /// Takes what the user asks while following. `next_block` is the first frame not yet
    /// rendered.
    pub fn intent(&mut self, intent: Intent, transport: &Transport, next_block: Frame) -> Reply {
        let transport = transport.at(next_block);
        let mut kept = self.take_kept(transport);
        let mut reply = Reply::default();
        match intent {
            Intent::Tempo(map) => {
                kept.tempo = map;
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

    /// Returns the app's tempo map: the one [`unfollow`](Self::unfollow) gives back, with the
    /// edits made while following. While following, `transport` publishes another, at the
    /// source's tempo or speed. Before the follower has published any, it is `transport`'s own.
    ///
    /// What an app tells the source of a beat, it works out from this map.
    #[must_use]
    pub fn app_tempo_map<'a>(&'a self, transport: &'a Transport) -> &'a TempoMap {
        self.kept
            .as_ref()
            .map_or_else(|| transport.tempo_map(), |kept| &kept.tempo)
    }

    /// Ends following and returns the commands that give the app its tempo map and loop back,
    /// with the edits made while following. The transport rolls on or stays stopped, as it is.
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
            map: kept.tempo,
            at,
        });
        commands.push(Command::Loop {
            region: kept.loop_region,
            at,
        });
        commands
    }

    /// Returns a reading of it.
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

    /// Returns when the freewheel ends, by the input's clock, or `None` when nothing waits on
    /// time. The [`step`](Self::step) whose frame is heard then stops the transport.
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
    fn take_kept(&mut self, transport: &Transport) -> Kept {
        self.kept.take().unwrap_or_else(|| Kept {
            tempo: transport.tempo_map().clone(),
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

/// Whether `a` and `b` are the same map but for tempos too close to be worth a command.
fn is_near(a: &TempoMap, b: &TempoMap) -> bool {
    let tempo = |a: Bpm, b: Bpm| a.abs_diff(b) < TEMPO_STEP;
    let transition = |a: Transition, b: Transition| match (a, b) {
        (Transition::Step, Transition::Step) => true,
        (Transition::RampTime { end: a }, Transition::RampTime { end: b })
        | (Transition::RampBeats { end: a }, Transition::RampBeats { end: b }) => match (a, b) {
            (Some(a), Some(b)) => tempo(a, b),
            (a, b) => a == b,
        },
        _ => false,
    };
    a.points().len() == b.points().len()
        && a.points().iter().zip(b.points()).all(|(a, b)| {
            a.beat == b.beat && tempo(a.tempo, b.tempo) && transition(a.transition, b.transition)
        })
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
