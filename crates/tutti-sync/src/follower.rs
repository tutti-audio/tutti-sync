use crate::event::SourceEvent;
use crate::trim::Trim;
use arrayvec::ArrayVec;
use core::time::Duration;
use tutti_timeline::tutti_tempo::TempoMap;
use tutti_timeline::{At, Command, LoopRegion, Playback, StopMode, Transport};
use tutti_ump::Instant;
use tutti_units::{Beat, Bpm, Frame, Samples, Seconds};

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
pub enum Freewheel {
    /// Roll on at the source's last tempo for this long, then stop and wait for the source to
    /// start again.
    For(Seconds),
    /// Roll on until the source returns or says to stop.
    Unlimited,
}

/// How a [`Follower`] follows.
#[derive(Clone, Copy, Debug, PartialEq)]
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
    /// Change the tempo map. It is kept for [`Follower::unfollow`] and not heard while
    /// following, so an app can show its tempo control as inactive.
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
    /// of song; `None` unless rolling, and from a move until the next comparison.
    pub error: Option<Seconds>,
    /// The source's tempo, if it has given one.
    pub tempo: Option<Bpm>,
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
    beat: Option<Beat>,
}

/// What the events have said of the source.
#[derive(Clone, Copy, Debug, Default)]
struct Source {
    rolling: bool,
    /// The latest reading of its position.
    reading: Option<(Instant, Beat)>,
    tempo: Option<Bpm>,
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
/// cannot be taken back, so while one has not taken effect the step gives no correction, and
/// after it the step compares the snapshot with what it wants and gives the difference: a
/// refused command is given again.
///
/// - **Position.** The transport's beat on a frame is to equal the source's beat at the instant
///   that frame is heard. The difference is closed by the tempo: the source's, raised by up to
///   2 % by a proportional and integral correction (1 /s and 0.5 /s²), at most every 250 ms
///   once locked and at once before. Past a quarter beat for half a second, the transport is
///   moved.
/// - **Start.** From stopped, the transport starts on the source's start position, so its
///   attack is heard, and catches up; if that would leave it past a quarter beat behind, it
///   starts where the source then is. A Start while rolling, or before a stop has taken
///   effect, moves it to where the source is.
/// - **Stopped.** A stop pauses on the source's position, a locate moves a stopped transport,
///   and the source's tempo is followed while it gives one.
/// - **Loop.** While the source owns the position, the loop is off.
/// - **Silence.** See [`Freewheel`]. Once the freewheel has stopped the transport, the
///   source's ticks alone do not start it again, as many sources send them while stopped: a
///   Start or a Continue does. A Stop lost in a silence shorter than the freewheel is not seen.
///
/// A transport that follows is not one to send time code from, since the seconds of the map it
/// publishes are not those of the app's song: an app that has to pass time code on passes on
/// what it receives.
///
/// The app writes play, stop, seek, tempo and loop through [`intent`](Self::intent) while
/// following, not to the machine. [`source`](Self::source) does not allocate;
/// [`step`](Self::step) allocates when it makes a tempo map, and once to keep the app's.
///
/// # Examples
///
/// ```
/// use tutti_sync::{FollowSettings, Follower, Heard, SourceEvent};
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
/// follower.source(SourceEvent::Start { at, beat: Beat::ZERO });
/// follower.source(SourceEvent::Timing { at, beat: Some(Beat::ZERO), tempo: Some(bpm), locked: true });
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
    /// A start to act on, with the source's start beat.
    start: Option<Beat>,
    halt: Option<Halt>,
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
            SourceEvent::Start { at, beat } => {
                self.source.rolling = true;
                self.source.reading = Some((at, beat));
                self.source.lost = false;
                self.waits_for_start = false;
                if self.following != Following::Disarmed {
                    self.following = Following::Rolling;
                    self.start = Some(beat);
                    self.halt = None;
                    self.fresh = true;
                }
            }
            SourceEvent::Timing {
                at,
                beat,
                tempo,
                locked,
            } => {
                self.source.tempo = tempo.or(self.source.tempo);
                self.source.locked = locked;
                if let Some(beat) = beat {
                    self.source.rolling = true;
                    self.source.reading = Some((at, beat));
                    self.source.lost = false;
                    if matches!(self.following, Following::Freewheeling { .. }) {
                        self.following = Following::Rolling;
                    }
                }
                if locked {
                    self.source.finding = false;
                }
            }
            SourceEvent::Stop { beat, .. } => {
                self.source.rolling = false;
                self.source.lost = false;
                self.source.reading = None;
                self.waits_for_start = false;
                if rolled {
                    self.following = Following::Armed;
                    self.start = None;
                    self.halt = Some(Halt { stop: true, beat });
                    self.fresh = true;
                } else if self.following == Following::Armed && beat.is_some() {
                    let stop = self.halt.is_some_and(|halt| halt.stop);
                    self.halt = Some(Halt { stop, beat });
                    self.fresh = true;
                }
            }
            SourceEvent::Locate { beat } => {
                if self.following == Following::Armed && !self.source.rolling {
                    let stop = self.halt.is_some_and(|halt| halt.stop);
                    self.halt = Some(Halt {
                        stop,
                        beat: Some(beat),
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
        self.keep(transport);
        self.next_block = next_block;
        let target = next_block + latency + transport.max_block();
        let rate = transport.rate().get();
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
            self.halt = Some(Halt {
                stop: true,
                beat: None,
            });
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

        // Where the source is when `target` is heard.
        let source_beat = self.source.reading.map(|(read, beat)| {
            let bpm = self
                .source
                .tempo
                .unwrap_or_else(|| transport.position_at(target).tempo);
            let since = until_heard(read) + self.settings.offset.get();
            Beat::new(beat.get() + since * bpm.get() / 60.0)
        });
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
                        let moving =
                            rolls || matches!(transport.playback(), Playback::Playing { .. });
                        let to = if moving || source.get() - to.get() > SLIP_BEATS {
                            source
                        } else {
                            to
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
                    && let (Some(source), Some(bpm)) = (source_beat, self.source.tempo)
                {
                    let ahead = source.get() - transport.position_at(target).beat.get();
                    let error = ahead * 60.0 / bpm.get();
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
                        tempo = Bpm::new(bpm.get() * (1.0 + raise));
                        self.corrected = Some(target);
                    }
                }
                if !position.is_empty() {
                    tempo = self.source.tempo;
                }
            }
            Following::Freewheeling { .. } => {
                if !rolls && !pending {
                    position.push(Command::Play { at });
                    will_roll = true;
                }
                // At the source's tempo, without the correction.
                if fresh || !pending {
                    tempo = self.source.tempo;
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
                    let moves = !will_roll && halt.beat.is_some_and(|beat| !stopped_on(beat));
                    if let Some(beat) = halt.beat
                        && moves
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
                        tempo = self.source.tempo;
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
        let current = transport.tempo_map().constant_tempo();
        if let Some(bpm) = tempo
            && current.is_none_or(|current| current.abs_diff(bpm) >= TEMPO_STEP)
        {
            commands.push(Command::Tempo {
                map: TempoMap::constant(bpm),
                at,
            });
        }
        commands.extend(position);
        if !commands.is_empty() {
            self.issued = Some(target);
            self.will_roll = will_roll;
        }
        commands
    }

    /// Takes what the user asks while following. `next_block` is the first frame not yet
    /// rendered.
    pub fn intent(&mut self, intent: Intent, transport: &Transport, next_block: Frame) -> Reply {
        self.keep(transport);
        let mut reply = Reply::default();
        match intent {
            Intent::Tempo(map) => {
                if let Some(kept) = &mut self.kept {
                    kept.tempo = map;
                }
            }
            Intent::Loop(region) => {
                if let Some(kept) = &mut self.kept {
                    kept.loop_region = region;
                }
            }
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
                    // Not before a start already given.
                    let at = pending.map_or(At::NextBlock, At::Frame);
                    reply.commands.push(Command::Stop {
                        at,
                        mode: StopMode::Pause,
                    });
                    self.issued = Some(pending.unwrap_or(next_block));
                    self.will_roll = false;
                    self.halt = Some(Halt {
                        stop: true,
                        beat: None,
                    });
                }
                reply.ask = Some(Ask::Stop);
            }
        }
        reply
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
            tempo: self.source.tempo,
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

    fn keep(&mut self, transport: &Transport) {
        if self.kept.is_none() {
            self.kept = Some(Kept {
                tempo: transport.tempo_map().clone(),
                loop_region: transport.loop_region(),
            });
        }
    }

    /// Starts the correction anew from a move on `frame`.
    fn restart(&mut self, frame: Frame) {
        self.trim.reset();
        self.over = None;
        self.error = None;
        self.corrected = Some(frame);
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
