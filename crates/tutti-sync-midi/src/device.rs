//! A transport that follows a device: [`DeviceFollower`].

use alloc::vec::Vec;
use core::time::Duration;

use tutti_midi1::U14;
use tutti_midi1::system::{Common, Message as SystemMessage};
use tutti_sync::arrayvec::ArrayVec;
use tutti_sync::tutti_timeline::tutti_tempo::TempoMap;
use tutti_sync::tutti_timeline::{
    At, Command, CommandError, CommandId, LoopRegion, Machine, WaitingCommand,
};
use tutti_sync::tutti_units::{Beat, Frame, Losses, Samples};
use tutti_sync::{AppTransport, Ask, Follower, Following, Heard, Intent, Status};
use tutti_ump::sysex7::{Packets, Payload};
use tutti_ump::{Instant, Message, Ump};
use tutti_universal_sysex::machine_control::{Command as Control, Locate, Sequence};
use tutti_universal_sysex::mtc::Moment;

use crate::config::{FollowConfig, FollowSource, MachineControl};
use crate::packet::PacketReader;

/// The longest time between two polls while following.
const POLL_INTERVAL: Duration = Duration::from_millis(10);

/// The most packets one message to the device takes: eleven bytes, six to a packet.
const PACKETS: usize = 3;

/// The last sixteenth note a Song Position Pointer can state.
const LAST_SIXTEENTH: f64 = 16_383.0;

/// Where rendering is at one call of a [`DeviceFollower`].
///
/// # Examples
///
/// Frame 960 is the next to render, the graph's latency is 480 frames, and frame 960 is heard
/// 30 ms after the program started:
///
/// ```
/// use tutti_sync_midi::RenderPosition;
/// use tutti_sync_midi::tutti_sync::Heard;
/// use tutti_sync_midi::tutti_sync::tutti_units::{Frame, Samples};
/// use tutti_sync_midi::tutti_ump::Instant;
///
/// let heard = Heard { frame: Frame::new(960), at: Instant::from_micros(30_000) };
/// let position =
///     RenderPosition::new(Frame::new(960), Samples::new(480)).with_heard(Some(heard));
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RenderPosition {
    next_block: Frame,
    latency: Samples,
    heard: Option<Heard>,
}

impl RenderPosition {
    /// Creates a position whose first frame not yet rendered is `next_block`, in a graph with the
    /// output latency `latency`. Nothing is heard: see [`with_heard`](Self::with_heard).
    ///
    /// Commands are given to the machine for `next_block + latency` at the earliest, the first
    /// frame that no node has rendered.
    ///
    /// [`RenderPosition`] has an example.
    #[must_use]
    pub const fn new(next_block: Frame, latency: Samples) -> Self {
        Self {
            next_block,
            latency,
            heard: None,
        }
    }

    /// Says when a frame of the output is heard, on the clock of the input. `None` means that no
    /// sound card plays: nothing is moved to the device then.
    ///
    /// [`RenderPosition`] has an example.
    #[must_use]
    pub const fn with_heard(mut self, heard: Option<Heard>) -> Self {
        self.heard = heard;
        self
    }

    fn reachable(self) -> Frame {
        self.next_block + self.latency
    }
}

/// Where a command of the app went, from [`DeviceFollower::command`].
///
/// # Examples
///
/// See [`DeviceFollower::command`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandRoute {
    /// The machine has it, under this number.
    Queued(CommandId),
    /// The device decides it. A tempo or loop is kept for when the following ends.
    LeftToDevice,
}

/// What a [`DeviceFollower::poll`] did.
///
/// # Examples
///
/// See [`DeviceFollower`].
#[derive(Clone, Debug, Default, PartialEq)]
#[non_exhaustive]
pub struct Polled {
    /// The machine's transport has changed since the last poll, by this or another call of the
    /// follower: hand it to your readers. When `false`, the follower changed nothing.
    pub has_changed: bool,
    /// The app's loop, or tempo map, that cannot come back, as the machine refused it for good:
    /// such as a loop shorter than a block at the app's tempo. The error has the command.
    pub refused: Option<CommandError>,
}

/// What a [`DeviceFollower`] could not do, counted since it was made.
///
/// # Examples
///
/// See [`DeviceFollower::losses`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct FollowerLosses {
    /// Commands of the follower that the machine's full queue refused. What they would have done
    /// is asked for again at a later poll.
    pub commands: Losses,
    /// Messages for the device that will not be sent: its port closed or the configuration
    /// changed while they were due, or they cannot be said.
    pub messages: Losses,
}

/// A message due to the device, from [`DeviceFollower::outgoing`].
///
/// # Examples
///
/// See [`DeviceFollower::outgoing`].
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct Outgoing {
    /// The packets to send, in order.
    pub packets: ArrayVec<Ump, PACKETS>,
    number: u64,
}

/// A message that has not been sent.
#[derive(Clone, Copy, Debug)]
struct Due {
    ask: Ask,
    /// Tells it from a later one of the same kind.
    number: u64,
}

/// What is still to be given back to the app after the following ended.
#[derive(Clone, Debug, Default)]
struct Restore {
    /// A tempo map that is not queued yet.
    tempo: Option<TempoMap>,
    /// A loop that is not queued yet.
    region: Option<Option<LoopRegion>>,
    /// The queued tempo map and loop.
    queued_tempo: Option<CommandId>,
    queued_loop: Option<CommandId>,
    /// The machine's latest tempo and loop commands as the following ended. A newer one is the
    /// app's, and wins over what waits here.
    latest_tempo: Option<CommandId>,
    latest_loop: Option<CommandId>,
    /// What the machine refused for good, until a poll returns it.
    refused: Option<CommandError>,
}

/// Has a transport follow a device that sends MIDI Clock or MIDI Time Code.
///
/// It reads the packets of the device's port, starts, stops, moves and paces a [`Machine`] to
/// match, takes what the app wants meanwhile, and gives the app's tempo map and loop back at the
/// end. It reads no clock, opens no port and no sound card.
///
/// **Dropping it gives nothing back.** To stop following, call [`end`](Self::end), and go on
/// polling until [`is_finished`](Self::is_finished). The machine's queue can be full, so giving
/// back may take several polls.
///
/// # Calls
///
/// - Pass each packet of the port to [`receive`](Self::receive), and a closed port to
///   [`port_closed`](Self::port_closed).
/// - [`poll`](Self::poll) after a `receive` that returns `true`, after each
///   [`Machine::advance`], and at [`deadline`](Self::deadline).
/// - While it exists, give the app's own commands to [`command`](Self::command), not to the
///   machine.
/// - Send what [`outgoing`](Self::outgoing) returns, if the device is driven.
///
/// [`new`](Self::new), [`set_config`](Self::set_config), [`command`](Self::command) and
/// [`end`](Self::end) may change the machine's transport too. [`Polled::has_changed`] of the next poll
/// says so.
///
/// # Examples
///
/// A device starts, at an app that does nothing:
///
/// ```
/// use tutti_sync_midi::{DeviceFollower, FollowConfig, RenderPosition};
/// use tutti_sync_midi::tutti_midi1::system::{Message as System, RealTime};
/// use tutti_sync_midi::tutti_sync::Heard;
/// use tutti_sync_midi::tutti_sync::tutti_timeline::tutti_music::MeterMap;
/// use tutti_sync_midi::tutti_sync::tutti_timeline::tutti_tempo::TempoMap;
/// use tutti_sync_midi::tutti_sync::tutti_timeline::{Machine, PlayState, Transport};
/// use tutti_sync_midi::tutti_sync::tutti_units::{Bpm, Frame, SampleRate, Samples};
/// use tutti_sync_midi::tutti_ump::{Group, Instant, Message, Ump};
///
/// let map = TempoMap::constant(Bpm::new(120.0).unwrap());
/// let transport =
///     Transport::new(map, MeterMap::default(), SampleRate::HZ_48000, Samples::new(480));
/// let mut machine = Machine::new(transport);
/// // Nothing is rendered yet, and frame 0 is heard 20 ms from now.
/// let now = Instant::from_micros(0);
/// let heard = Heard { frame: Frame::ZERO, at: Instant::from_micros(20_000) };
/// let position =
///     RenderPosition::new(Frame::ZERO, Samples::new(480)).with_heard(Some(heard));
///
/// let (mut follower, _taken) =
///     DeviceFollower::new(FollowConfig::midi_clock(), &mut machine, &position);
/// let packet = |message| Ump::from(Message::System(Group::MIN, System::RealTime(message)));
/// follower.receive(packet(RealTime::Start), now);
/// assert!(follower.receive(packet(RealTime::TimingClock), now));
/// assert!(follower.poll(&mut machine, &position, now).has_changed);
///
/// let due = machine.deadline().unwrap();
/// machine.advance(due);
/// assert_eq!(machine.transport().position_at(due).state, PlayState::Playing);
///
/// // The end. Poll until it is finished.
/// follower.end(&mut machine, &position);
/// while !follower.is_finished() {
///     if let Some(due) = machine.deadline() {
///         machine.advance(due);
///     }
///     follower.poll(&mut machine, &position, now);
/// }
/// ```
#[derive(Debug)]
pub struct DeviceFollower {
    config: FollowConfig,
    reader: PacketReader,
    /// `None` once ended.
    follower: Option<Follower>,
    /// The app's tempo map and loop as the following began, and as it ended. While following, the
    /// follower has the current ones.
    app: AppTransport,
    /// The commands of this value that may still wait.
    own: ArrayVec<CommandId, { Machine::CAPACITY }>,
    restore: Restore,
    due: ArrayVec<Due, 2>,
    due_count: u64,
    losses: FollowerLosses,
    has_changed: bool,
    is_finished: bool,
}

impl DeviceFollower {
    /// Starts to follow.
    ///
    /// The tempo map and loop that the app has are kept for the end: those of the transport on the
    /// first frame that can be reached, or of a tempo or loop command that still waits, if it is
    /// the last one given. The device now decides the play, seek, tempo and loop commands that
    /// still wait in `machine`, so they are cancelled and returned. Stops and meters stay. It takes
    /// the machine to have one giver of commands.
    ///
    /// [`DeviceFollower`] has an example.
    #[must_use = "the cancelled commands were the app's"]
    pub fn new(
        config: FollowConfig,
        machine: &mut Machine,
        position: &RenderPosition,
    ) -> (Self, Vec<WaitingCommand>) {
        let now = machine.transport().at(position.reachable());
        let app = AppTransport {
            tempo_map: now.tempo_map().clone(),
            loop_region: now.loop_region(),
        };
        let mut follower = Self {
            reader: reader(config.source),
            config,
            follower: None,
            app: app.clone(),
            own: ArrayVec::new(),
            restore: Restore::default(),
            due: ArrayVec::new(),
            due_count: 0,
            losses: FollowerLosses::default(),
            has_changed: false,
            is_finished: false,
        };
        let taken = follower.take_over(app, machine, position);
        (follower, taken)
    }

    /// Follows with another configuration: the newest one wins, also after [`end`](Self::end).
    ///
    /// The app's tempo map and loop go over to the new following, and the commands that wait are
    /// cancelled and returned as by [`new`](Self::new). Messages that were due are dropped and
    /// counted. It works without a [`Heard`] too.
    ///
    /// # Examples
    ///
    /// ```
    /// # use tutti_sync_midi::{DeviceFollower, FollowConfig, RenderPosition};
    /// # use tutti_sync_midi::tutti_sync::tutti_timeline::tutti_music::MeterMap;
    /// # use tutti_sync_midi::tutti_sync::tutti_timeline::tutti_tempo::TempoMap;
    /// # use tutti_sync_midi::tutti_sync::tutti_timeline::{Machine, Transport};
    /// # use tutti_sync_midi::tutti_sync::tutti_units::{Bpm, Frame, SampleRate, Samples};
    /// # use tutti_sync_midi::tutti_universal_sysex::mtc::Labels;
    /// # let map = TempoMap::constant(Bpm::new(120.0).unwrap());
    /// # let transport =
    /// #     Transport::new(map.clone(), MeterMap::default(), SampleRate::HZ_48000, Samples::new(480));
    /// # let mut machine = Machine::new(transport);
    /// # let position = RenderPosition::new(Frame::ZERO, Samples::ZERO);
    /// let (mut follower, _) =
    ///     DeviceFollower::new(FollowConfig::midi_clock(), &mut machine, &position);
    /// let midnight = Labels { hours: 0, minutes: 0, seconds: 0, frames: 0 };
    /// let _ = follower.set_config(FollowConfig::time_code(midnight), &mut machine, &position);
    /// assert_eq!(follower.app_transport().tempo_map, map);
    /// ```
    #[must_use = "the cancelled commands were the app's"]
    pub fn set_config(
        &mut self,
        config: FollowConfig,
        machine: &mut Machine,
        position: &RenderPosition,
    ) -> Vec<WaitingCommand> {
        let app = match &self.follower {
            Some(follower) => follower.app().unwrap_or(&self.app).clone(),
            None => {
                let now = machine.transport().at(position.reachable());
                AppTransport {
                    tempo_map: now.tempo_map().clone(),
                    loop_region: now.loop_region(),
                }
            }
        };
        self.reader = reader(config.source);
        self.config = config;
        self.drop_due();
        self.take_over(app, machine, position)
    }

    /// Takes a packet of the device's port, which arrived at `at`. Returns whether the device said
    /// something, so that a [`poll`](Self::poll) is due at once.
    ///
    /// Once ended it reads nothing. It does not allocate.
    ///
    /// [`DeviceFollower`] has an example.
    pub fn receive(&mut self, packet: Ump, at: Instant) -> bool {
        let Some(follower) = &mut self.follower else {
            return false;
        };
        let events = self.reader.receive(packet, at);
        let said = !events.is_empty();
        for event in events {
            follower.source(event);
        }
        // The device has started by itself: it needs no play.
        if self.reader.source_plays() {
            self.due.retain(|due| due.ask != Ask::Play);
        }
        said
    }

    /// Takes note that the device's port closed at `at`: a device that played is lost at once.
    /// Returns whether a [`poll`](Self::poll) is due for it.
    ///
    /// The messages that were due are dropped and counted, so that none is sent when the port is
    /// back, long after it was asked for.
    ///
    /// # Examples
    ///
    /// See [`losses`](Self::losses).
    pub fn port_closed(&mut self, at: Instant) -> bool {
        self.drop_due();
        let Some(follower) = &mut self.follower else {
            return false;
        };
        let lost = self.reader.on_close(at);
        let said = lost.is_some();
        if let Some(event) = lost {
            follower.source(event);
        }
        said
    }

    /// Brings `machine` to the device, or, once ended, gives the app back what is still to be
    /// given.
    ///
    /// It notices a device that has gone silent by `now`, and the end of a freewheel. Without a
    /// [`Heard`] in `position` nothing is moved, but giving back goes on.
    ///
    /// [`DeviceFollower`] has an example.
    pub fn poll(
        &mut self,
        machine: &mut Machine,
        position: &RenderPosition,
        now: Instant,
    ) -> Polled {
        if let Some(follower) = &mut self.follower {
            if let Some(event) = self.reader.on_timeout(now) {
                follower.source(event);
            }
            if let Some(heard) = position.heard {
                let commands = follower.step(
                    machine.transport(),
                    heard,
                    position.next_block,
                    position.latency,
                );
                for command in commands {
                    // The follower asks again at a later step for what a full queue left out.
                    if self.queue(machine, command, position.reachable()).is_err() {
                        self.losses.commands += Losses::refused(1);
                    }
                }
            }
        } else {
            self.queue_restore(machine, position.reachable());
        }
        self.look_for_the_end(machine);
        Polled {
            has_changed: core::mem::take(&mut self.has_changed),
            refused: self.restore.refused.take(),
        }
    }

    /// Takes a command of the app, for as long as this value exists.
    ///
    /// While following:
    ///
    /// - **Play** never starts the song itself. After a stop it lets the device start it again, and
    ///   the device is asked to play.
    /// - **Stop** is queued for the next block whatever its time, and no start of the device is
    ///   followed until the next play. The device is asked to stop.
    /// - **Seek** is left to the device, which is asked to locate.
    /// - **Loop**, and a **tempo** with MIDI Clock, are kept for the end.
    /// - A **tempo** with time code is queued for the next block: the map says which beat a time of
    ///   the device is.
    /// - A **meter** is queued as given.
    ///
    /// After [`end`](Self::end) every command is queued as given. A play, stop or seek that takes
    /// effect at once first takes back the moves of the follower that still wait and would undo it.
    ///
    /// It works without a [`Heard`] too: a sound card that is gone for a while changes nothing
    /// here.
    ///
    /// # Errors
    ///
    /// As [`Machine::command`]. A command that could never take effect is an error also where the
    /// device would decide it. A stop that a full queue refuses changes nothing.
    ///
    /// # Examples
    ///
    /// ```
    /// # use tutti_sync_midi::{CommandRoute, DeviceFollower, FollowConfig, RenderPosition};
    /// # use tutti_sync_midi::tutti_sync::tutti_timeline::tutti_music::MeterMap;
    /// # use tutti_sync_midi::tutti_sync::tutti_timeline::tutti_tempo::TempoMap;
    /// # use tutti_sync_midi::tutti_sync::tutti_timeline::{At, Command, Machine, StopMode, Transport};
    /// # use tutti_sync_midi::tutti_sync::tutti_units::{Bpm, Frame, SampleRate, Samples};
    /// # let map = TempoMap::constant(Bpm::new(120.0).unwrap());
    /// # let transport =
    /// #     Transport::new(map, MeterMap::default(), SampleRate::HZ_48000, Samples::new(480));
    /// # let mut machine = Machine::new(transport);
    /// # let position = RenderPosition::new(Frame::ZERO, Samples::ZERO);
    /// let (mut follower, _) =
    ///     DeviceFollower::new(FollowConfig::midi_clock(), &mut machine, &position);
    /// let play = Command::Play { at: At::NextBlock };
    /// assert_eq!(follower.command(&mut machine, &position, play)?, CommandRoute::LeftToDevice);
    ///
    /// let stop = Command::Stop { at: At::NextBar, mode: StopMode::Pause };
    /// let stopped = follower.command(&mut machine, &position, stop)?;
    /// assert!(matches!(stopped, CommandRoute::Queued(_)));
    /// # Ok::<(), tutti_sync_midi::tutti_sync::tutti_timeline::CommandError>(())
    /// ```
    pub fn command(
        &mut self,
        machine: &mut Machine,
        position: &RenderPosition,
        command: Command,
    ) -> Result<CommandRoute, CommandError> {
        let from = position.reachable();
        let next_block = position.next_block;
        if self.follower.is_none() {
            self.take_back(machine, &command, from);
            let id = self.give_app(machine, command, from)?;
            return Ok(CommandRoute::Queued(id));
        }
        // A wrong command is refused also where it is not queued.
        machine.check(&command)?;
        let at = At::NextBlock;
        let (queued, intent) = match command {
            Command::Play { .. } => (None, Intent::Play),
            // A stop always works, and does not wait for a time the device may never reach.
            Command::Stop { mode, .. } => {
                let stop = Command::Stop { at, mode };
                self.take_back(machine, &stop, from);
                (Some(stop), Intent::Stop)
            }
            Command::Seek { to, .. } => (None, Intent::Seek(to)),
            Command::Loop { region, .. } => (None, Intent::Loop(region)),
            Command::Tempo { map, .. } => {
                let timed = matches!(self.config.source, FollowSource::TimeCode { .. });
                let now = timed.then(|| Command::Tempo {
                    map: map.clone(),
                    at,
                });
                (now, Intent::Tempo(map))
            }
            other => return Ok(CommandRoute::Queued(self.give_app(machine, other, from)?)),
        };
        // Queued first: a command that the queue refuses changes nothing.
        let id = match queued {
            Some(command) => Some(self.give_app(machine, command, from)?),
            None => None,
        };
        let ask = self.follower.as_mut().and_then(|follower| {
            // What it answers for the transport is the app's own command, queued above.
            follower.intent(intent, machine.transport(), next_block).ask
        });
        if let Some(ask) = ask {
            self.push_due(ask);
        }
        Ok(id.map_or(CommandRoute::LeftToDevice, CommandRoute::Queued))
    }

    /// Stops following, and queues the app's tempo map and loop, as far as there is room. They
    /// include the changes made while following.
    ///
    /// What the follower still has waiting to start, stop or move the song happens: an app that
    /// ends the following as soon as the device stops gets the stop. The song goes on or stays
    /// stopped. It works without a [`Heard`] too, and does nothing if already ended.
    ///
    /// Go on polling until [`is_finished`](Self::is_finished). A tempo or loop that the app gives
    /// meanwhile wins over the one that waits to be given back. Messages still due can still be
    /// sent.
    ///
    /// [`DeviceFollower`] has an example.
    pub fn end(&mut self, machine: &mut Machine, position: &RenderPosition) {
        let Some(follower) = self.follower.take() else {
            return;
        };
        if let Some(app) = follower.app() {
            self.app = app.clone();
        }
        // Its tempo maps and loops would come after what is given back.
        let own = &self.own;
        let cancelled = machine.cancel_if(position.reachable(), |id, command| {
            own.contains(&id) && matches!(command, Command::Tempo { .. } | Command::Loop { .. })
        });
        self.has_changed |= cancelled.transport.is_some();
        for cancelled in cancelled.commands {
            self.own.retain(|id| *id != cancelled.id);
        }
        self.restore = Restore {
            tempo: Some(self.app.tempo_map.clone()),
            region: Some(self.app.loop_region),
            queued_tempo: None,
            queued_loop: None,
            latest_tempo: machine.latest_tempo_command(),
            latest_loop: machine.latest_loop_command(),
            refused: None,
        };
        self.queue_restore(machine, position.reachable());
        self.look_for_the_end(machine);
    }

    /// Returns whether the following has ended, the app's tempo map and loop are in force, and
    /// nothing of this value waits in the machine. It can be dropped then.
    ///
    /// It is as of the last [`poll`](Self::poll) or [`end`](Self::end).
    ///
    /// [`DeviceFollower`] has an example.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.is_finished
    }

    /// Returns when to [`poll`](Self::poll) next, if nothing else calls for it before: in 10 ms
    /// or sooner while following, and `None` once ended.
    ///
    /// An ended value waits for room in the machine's queue, which only a
    /// [`Machine::advance`] makes. Poll after each.
    ///
    /// # Examples
    ///
    /// ```
    /// # use tutti_sync_midi::{DeviceFollower, FollowConfig, RenderPosition};
    /// # use tutti_sync_midi::tutti_sync::tutti_timeline::tutti_music::MeterMap;
    /// # use tutti_sync_midi::tutti_sync::tutti_timeline::tutti_tempo::TempoMap;
    /// # use tutti_sync_midi::tutti_sync::tutti_timeline::{Machine, Transport};
    /// # use tutti_sync_midi::tutti_sync::tutti_units::{Bpm, Frame, SampleRate, Samples};
    /// # use tutti_sync_midi::tutti_ump::Instant;
    /// # let map = TempoMap::constant(Bpm::new(120.0).unwrap());
    /// # let transport =
    /// #     Transport::new(map, MeterMap::default(), SampleRate::HZ_48000, Samples::new(480));
    /// # let mut machine = Machine::new(transport);
    /// # let position = RenderPosition::new(Frame::ZERO, Samples::ZERO);
    /// let (mut follower, _) =
    ///     DeviceFollower::new(FollowConfig::midi_clock(), &mut machine, &position);
    /// let now = Instant::from_micros(0);
    /// assert_eq!(follower.deadline(now), Some(Instant::from_micros(10_000)));
    /// follower.end(&mut machine, &position);
    /// assert_eq!(follower.deadline(now), None);
    /// ```
    #[must_use]
    pub fn deadline(&self, now: Instant) -> Option<Instant> {
        let follower = self.follower.as_ref()?;
        let soon = now.checked_add(POLL_INTERVAL)?;
        let sooner = [self.reader.deadline(), follower.deadline()];
        let next = sooner.into_iter().flatten().fold(soon, Instant::min);
        Some(next.max(now))
    }

    /// Returns where the transport is with the device: [`Following::Disarmed`] once ended.
    ///
    /// # Examples
    ///
    /// ```
    /// # use tutti_sync_midi::{DeviceFollower, FollowConfig, RenderPosition};
    /// # use tutti_sync_midi::tutti_sync::Following;
    /// # use tutti_sync_midi::tutti_sync::tutti_timeline::tutti_music::MeterMap;
    /// # use tutti_sync_midi::tutti_sync::tutti_timeline::tutti_tempo::TempoMap;
    /// # use tutti_sync_midi::tutti_sync::tutti_timeline::{Machine, Transport};
    /// # use tutti_sync_midi::tutti_sync::tutti_units::{Bpm, Frame, SampleRate, Samples};
    /// # let map = TempoMap::constant(Bpm::new(120.0).unwrap());
    /// # let transport =
    /// #     Transport::new(map, MeterMap::default(), SampleRate::HZ_48000, Samples::new(480));
    /// # let mut machine = Machine::new(transport);
    /// # let position = RenderPosition::new(Frame::ZERO, Samples::ZERO);
    /// let (mut follower, _) =
    ///     DeviceFollower::new(FollowConfig::midi_clock(), &mut machine, &position);
    /// assert_eq!(follower.status().following, Following::Armed);
    /// follower.end(&mut machine, &position);
    /// assert_eq!(follower.status().following, Following::Disarmed);
    /// ```
    #[must_use]
    pub fn status(&self) -> Status {
        self.follower.as_ref().map_or(
            Status {
                following: Following::Disarmed,
                error: None,
                tempo: None,
                speed: None,
                slips: 0,
            },
            Follower::status,
        )
    }

    /// Returns the app's tempo map and loop: what comes back at the end, with the changes made
    /// while following. It is what a program saves while it follows, as the transport then has
    /// the device's.
    ///
    /// [`set_config`](Self::set_config) has an example.
    #[must_use]
    pub fn app_transport(&self) -> &AppTransport {
        let current = self.follower.as_ref().and_then(Follower::app);
        current.unwrap_or(&self.app)
    }

    /// Returns the next message due to the device, or `None`.
    ///
    /// It stays due until [`mark_sent`](Self::mark_sent): if the port refuses it, send it at a
    /// later call. Send all its packets in one call to a port that takes a call whole or not at
    /// all, as they are parts of one message. At most a play or stop and a locate are due, in the order asked for. A newer
    /// one of either takes the place of the older.
    ///
    /// A locate may have to wait, and does not keep the other message back meanwhile. One for time
    /// code waits until the device has stated a time code, which gives the rate. A Song Position
    /// Pointer may only be sent to a device that does not play (MIDI 1.0 p.29): one asked for
    /// after a stop waits until the device has stopped, and one asked for while it plays on is
    /// dropped and counted. So is a beat that no pointer can state: before 0, or past 4095.75.
    ///
    /// Nothing is due without [`FollowConfig::control`].
    ///
    /// # Examples
    ///
    /// ```
    /// # use tutti_sync_midi::{DeviceFollower, FollowConfig, MachineControl, RenderPosition};
    /// # use tutti_sync_midi::tutti_sync::tutti_timeline::tutti_music::MeterMap;
    /// # use tutti_sync_midi::tutti_sync::tutti_timeline::tutti_tempo::TempoMap;
    /// # use tutti_sync_midi::tutti_sync::tutti_timeline::{At, Command, Machine, Transport};
    /// # use tutti_sync_midi::tutti_sync::tutti_units::{Bpm, Frame, SampleRate, Samples};
    /// # use tutti_sync_midi::tutti_ump::Group;
    /// # use tutti_sync_midi::tutti_universal_sysex::Recipient;
    /// # let map = TempoMap::constant(Bpm::new(120.0).unwrap());
    /// # let transport =
    /// #     Transport::new(map, MeterMap::default(), SampleRate::HZ_48000, Samples::new(480));
    /// # let mut machine = Machine::new(transport);
    /// # let position = RenderPosition::new(Frame::ZERO, Samples::ZERO);
    /// let mut config = FollowConfig::midi_clock();
    /// config.control = Some(MachineControl::new(Recipient::AllCall, Group::MIN));
    /// let (mut follower, _) = DeviceFollower::new(config, &mut machine, &position);
    /// follower.command(&mut machine, &position, Command::Play { at: At::NextBlock })?;
    ///
    /// let message = follower.outgoing().unwrap();
    /// // Send `message.packets`, and then:
    /// follower.mark_sent(&message);
    /// assert!(follower.outgoing().is_none());
    /// # Ok::<(), tutti_sync_midi::tutti_sync::tutti_timeline::CommandError>(())
    /// ```
    #[must_use]
    pub fn outgoing(&self) -> Option<Outgoing> {
        let control = self.config.control?;
        self.due.iter().find_map(|due| {
            Some(Outgoing {
                packets: self.packets(due.ask, control)?,
                number: due.number,
            })
        })
    }

    /// Says that `sent` was taken by the port, so that it is not due any more.
    ///
    /// If a newer message has taken its place meanwhile, the newer one stays due.
    ///
    /// [`outgoing`](Self::outgoing) has an example.
    pub fn mark_sent(&mut self, sent: &Outgoing) {
        self.due.retain(|due| due.number != sent.number);
    }

    /// Returns what could not be done, counted since the value was made.
    ///
    /// # Examples
    ///
    /// ```
    /// # use tutti_sync_midi::{DeviceFollower, FollowConfig, MachineControl, RenderPosition};
    /// # use tutti_sync_midi::tutti_sync::tutti_timeline::tutti_music::MeterMap;
    /// # use tutti_sync_midi::tutti_sync::tutti_timeline::tutti_tempo::TempoMap;
    /// # use tutti_sync_midi::tutti_sync::tutti_timeline::{At, Command, Machine, Transport};
    /// # use tutti_sync_midi::tutti_sync::tutti_units::{Bpm, Frame, SampleRate, Samples};
    /// # use tutti_sync_midi::tutti_ump::{Group, Instant};
    /// # use tutti_sync_midi::tutti_universal_sysex::Recipient;
    /// # let map = TempoMap::constant(Bpm::new(120.0).unwrap());
    /// # let transport =
    /// #     Transport::new(map, MeterMap::default(), SampleRate::HZ_48000, Samples::new(480));
    /// # let mut machine = Machine::new(transport);
    /// # let position = RenderPosition::new(Frame::ZERO, Samples::ZERO);
    /// let mut config = FollowConfig::midi_clock();
    /// config.control = Some(MachineControl::new(Recipient::AllCall, Group::MIN));
    /// let (mut follower, _) = DeviceFollower::new(config, &mut machine, &position);
    /// follower.command(&mut machine, &position, Command::Play { at: At::NextBlock })?;
    ///
    /// // The cable is pulled before the play was sent.
    /// follower.port_closed(Instant::from_micros(0));
    /// assert!(follower.outgoing().is_none());
    /// assert_eq!(follower.losses().messages.refused, 1);
    /// # Ok::<(), tutti_sync_midi::tutti_sync::tutti_timeline::CommandError>(())
    /// ```
    #[must_use]
    pub fn losses(&self) -> FollowerLosses {
        self.losses
    }

    /// Follows from here on, keeping `app` for the end.
    fn take_over(
        &mut self,
        mut app: AppTransport,
        machine: &mut Machine,
        position: &RenderPosition,
    ) -> Vec<WaitingCommand> {
        let from = position.reachable();
        // What was to be given back, unless the app has given a newer one since.
        self.drop_superseded(machine);
        let restore = core::mem::take(&mut self.restore);
        if let Some(map) = restore.tempo {
            app.tempo_map = map;
        }
        if let Some(region) = restore.region {
            app.loop_region = region;
        }
        let latest_tempo = machine.latest_tempo_command();
        let latest_loop = machine.latest_loop_command();
        let own = &self.own;
        let cancelled = machine.cancel_if(from, |id, command| match command {
            Command::Tempo { .. } | Command::Loop { .. } => true,
            // The follower's own moves still happen.
            Command::Play { .. } | Command::Seek { .. } => !own.contains(&id),
            _ => false,
        });
        self.has_changed |= cancelled.transport.is_some();
        let mut taken = Vec::new();
        for cancelled in cancelled.commands {
            let id = Some(cancelled.id);
            let is_own = self.own.contains(&cancelled.id);
            // Only the last one given counts, and none of the follower's own: an older one that
            // waited for a later beat does not undo what was given since.
            let counts = !is_own || id == restore.queued_tempo || id == restore.queued_loop;
            match &cancelled.command {
                Command::Tempo { map, .. } if counts && id == latest_tempo => {
                    app.tempo_map = map.clone();
                }
                Command::Loop { region, .. } if counts && id == latest_loop => {
                    app.loop_region = *region;
                }
                _ => {}
            }
            if is_own {
                self.own.retain(|own| *own != cancelled.id);
            } else {
                taken.push(cancelled);
            }
        }
        self.app = app.clone();
        self.follower = Some(Follower::new(self.config.settings).with_app(app));
        self.is_finished = false;
        taken
    }

    /// Queues `command` of this value, and remembers it.
    fn queue(
        &mut self,
        machine: &mut Machine,
        command: Command,
        from: Frame,
    ) -> Result<CommandId, CommandError> {
        let queued = machine.command(command, from)?;
        let id = queued.id;
        self.has_changed |= queued.transport.is_some();
        self.own.retain(|own| machine.is_waiting(*own));
        // No more wait than the machine has room for, so this one fits.
        let _ = self.own.try_push(id);
        Ok(id)
    }

    /// Queues a command of the app.
    fn give_app(
        &mut self,
        machine: &mut Machine,
        command: Command,
        from: Frame,
    ) -> Result<CommandId, CommandError> {
        let queued = machine.command(command, from)?;
        self.has_changed |= queued.transport.is_some();
        Ok(queued.id)
    }

    /// Takes back what the follower has waiting that would undo `command` of the app, which is
    /// about to be queued.
    fn take_back(&mut self, machine: &mut Machine, command: &Command, from: Frame) {
        // The app chose the moment of a tempo map, a loop or a meter.
        if !matches!(
            command,
            Command::Play { .. } | Command::Stop { .. } | Command::Seek { .. }
        ) {
            return;
        }
        let own = &self.own;
        let cancelled = machine.cancel_undoing_if(command, from, |id, _| own.contains(&id));
        self.has_changed |= cancelled.transport.is_some();
        for cancelled in cancelled.commands {
            self.own.retain(|id| *id != cancelled.id);
        }
    }

    /// Forgets what waits to be given back where the app has given a newer one.
    fn drop_superseded(&mut self, machine: &Machine) {
        if machine.latest_tempo_command() != self.restore.latest_tempo {
            self.restore.tempo = None;
        }
        if machine.latest_loop_command() != self.restore.latest_loop {
            self.restore.region = None;
        }
    }

    /// Queues what is still to be given back, as far as that can be done.
    fn queue_restore(&mut self, machine: &mut Machine, from: Frame) {
        self.drop_superseded(machine);
        let at = At::NextBlock;
        if let Some(map) = self.restore.tempo.take() {
            let command = Command::Tempo {
                map: map.clone(),
                at,
            };
            match self.queue(machine, command, from) {
                Ok(id) => {
                    self.restore.queued_tempo = Some(id);
                    // It is now the latest, and is not the app's.
                    self.restore.latest_tempo = Some(id);
                }
                // The loop waits too.
                Err(CommandError::Full(_)) => {
                    self.restore.tempo = Some(map);
                    return;
                }
                Err(error) => self.restore.refused = Some(error),
            }
        }
        let Some(region) = self.restore.region.take() else {
            return;
        };
        match self.queue(machine, Command::Loop { region, at }, from) {
            Ok(id) => {
                self.restore.queued_loop = Some(id);
                self.restore.latest_loop = Some(id);
            }
            // It can be too short at the device's tempo, which is in force until the tempo map
            // given back is. After that a refusal is final.
            Err(error) => {
                let tempo_waits = self
                    .restore
                    .queued_tempo
                    .is_some_and(|id| machine.is_waiting(id));
                if tempo_waits || matches!(error, CommandError::Full(_)) {
                    self.restore.region = Some(region);
                } else {
                    self.restore.refused = Some(error);
                }
            }
        }
    }

    fn look_for_the_end(&mut self, machine: &Machine) {
        self.own.retain(|own| machine.is_waiting(*own));
        self.is_finished = self.follower.is_none()
            && self.restore.refused.is_none()
            && self.restore.tempo.is_none()
            && self.restore.region.is_none()
            && self.own.is_empty();
    }

    fn push_due(&mut self, ask: Ask) {
        if self.config.control.is_none() {
            return;
        }
        let is_locate = matches!(ask, Ask::Locate(_));
        self.due
            .retain(|due| matches!(due.ask, Ask::Locate(_)) != is_locate);
        if let Ask::Locate(beat) = ask
            && self.config.source == FollowSource::MidiClock
            && (sixteenth(beat).is_none() || self.reader.source_plays() && !self.is_stopped())
        {
            self.losses.messages += Losses::refused(1);
            return;
        }
        self.due_count += 1;
        let number = self.due_count;
        // One play or stop and one locate at most.
        let _ = self.due.try_push(Due { ask, number });
    }

    /// Whether the app's stop is in force.
    fn is_stopped(&self) -> bool {
        self.status().following == Following::Disarmed
    }

    fn drop_due(&mut self) {
        let dropped = self.due.len() as u64;
        self.due.clear();
        self.losses.messages += Losses::refused(dropped);
    }

    /// The packets that say `ask`, or `None` while it cannot be said.
    fn packets(&self, ask: Ask, control: MachineControl) -> Option<ArrayVec<Ump, PACKETS>> {
        let command = match (ask, self.config.source) {
            (Ask::Play, _) => Control::DeferredPlay,
            (Ask::Stop, _) => Control::Stop,
            (Ask::Locate(beat), FollowSource::MidiClock) => {
                if self.reader.source_plays() {
                    return None;
                }
                let pointer = SystemMessage::Common(Common::SongPositionPointer(sixteenth(beat)?));
                let mut packets = ArrayVec::new();
                packets.push(Ump::from(Message::System(control.group, pointer)));
                return Some(packets);
            }
            (Ask::Locate(beat), FollowSource::TimeCode { start }) => {
                let rate = self.reader.time_code_read()?.rate();
                let time = self.app_transport().tempo_map.seconds_at(beat);
                let position = Moment::from_seconds(time, start, rate).position();
                Control::Locate(Locate::Target(position))
            }
        };
        let mut commands = Sequence::new();
        // One command of at most eight bytes fits an empty list.
        commands.push(&command).ok()?;
        let payload = commands.payload(control.to);
        let payload = Payload::try_from(payload.as_bytes()).ok()?;
        Some(
            Packets::from_payload(control.group, payload)
                .take(PACKETS)
                .collect(),
        )
    }
}

fn reader(source: FollowSource) -> PacketReader {
    match source {
        FollowSource::MidiClock => PacketReader::midi_clock(),
        FollowSource::TimeCode { start } => PacketReader::time_code(start),
    }
}

/// The Song Position of `beat`, if a pointer can state it.
fn sixteenth(beat: Beat) -> Option<U14> {
    let sixteenths = beat.get() * 4.0;
    if !(0.0..=LAST_SIXTEENTH).contains(&sixteenths) {
        return None;
    }
    // Rounded to the nearest: not negative, so adding a half and cutting off does it.
    U14::new((sixteenths + 0.5) as u16)
}
