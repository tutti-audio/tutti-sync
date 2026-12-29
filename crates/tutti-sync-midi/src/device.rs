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
use tutti_sync::{AppTransport, Ask, Follower, Following, Freewheel, Heard, Intent, Status};
use tutti_ump::sysex7::{Packets, Payload};
use tutti_ump::{Instant, Message, Ump};
use tutti_universal_sysex::machine_control::{Command as Control, Locate, Sequence};
use tutti_universal_sysex::mtc::{Moment, Rate};

use crate::config::{FollowConfig, FollowSource, MachineControl};
use crate::packet::PacketReader;

/// The longest time between two polls while following.
const POLL_INTERVAL: Duration = Duration::from_millis(10);

/// How long a device that was told to stop may still be heard to play, before it is taken not to
/// answer Machine Control.
const ANSWER: Duration = Duration::from_secs(1);

/// The most messages that are due: a stop, a locate and a play.
const DUE: usize = 3;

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
    /// Messages for the device that will not be sent: they were due when
    /// [`clear_outgoing`](DeviceFollower::clear_outgoing) was called, the followed port closed or
    /// the configuration changed, or they cannot be said.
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
/// - Send what [`outgoing`](Self::outgoing) returns, if the device is driven, say so with
///   [`mark_sent`](Self::mark_sent), and call
///   [`clear_outgoing`](Self::clear_outgoing) when the port it goes to is gone.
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
    /// What is to be sent, in the order it is sent.
    due: ArrayVec<Due, DUE>,
    due_count: u64,
    /// Whether the app last asked the device to play or to stop, or it was last told to play,
    /// until the device is heard to do something of its own.
    motion_asked: Option<bool>,
    /// Whether a message that stops the device was sent, and it has not been heard to play since.
    has_sent_stop: bool,
    /// The frame rate the device's time code last stated.
    stated_rate: Option<Rate>,
    /// When a pointer that waits for the device to stop is given up.
    pointer_limit: Option<Instant>,
    /// Where the transport is to be moved if the engine does not move it.
    moved_to: Option<Beat>,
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
            motion_asked: None,
            has_sent_stop: false,
            stated_rate: None,
            pointer_limit: None,
            moved_to: None,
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
        self.clear_outgoing();
        self.has_sent_stop = false;
        self.stated_rate = None;
        // Both are about the old device.
        self.moved_to = None;
        self.pointer_limit = None;
        self.take_over(app, machine, position)
    }

    /// Takes a packet of the device's port, which arrived at `at`. Returns whether the device said
    /// something, so that a [`poll`](Self::poll) is due at once.
    ///
    /// Once ended it moves nothing and returns `false`, but still hears the device, which a
    /// message that is due may be waiting for. It does not allocate.
    ///
    /// [`DeviceFollower`] has an example.
    pub fn receive(&mut self, packet: Ump, at: Instant) -> bool {
        let played = self.reader.source_plays();
        let events = self.reader.receive(packet, at);
        if let Some(code) = self.reader.time_code_read() {
            self.stated_rate = Some(code.rate());
        }
        self.hear(played, at);
        let Some(follower) = &mut self.follower else {
            return false;
        };
        let said = !events.is_empty();
        for event in events {
            follower.source(event);
        }
        said
    }

    /// Takes note that the device's port closed at `at`: a device that played is lost at once.
    /// Returns whether a [`poll`](Self::poll) is due for it.
    ///
    /// The messages that were due are dropped and counted, as by
    /// [`clear_outgoing`](Self::clear_outgoing), so that none is sent when the port is back, long
    /// after it was asked for.
    ///
    /// # Examples
    ///
    /// See [`losses`](Self::losses).
    pub fn port_closed(&mut self, at: Instant) -> bool {
        self.clear_outgoing();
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
        let played = self.reader.source_plays();
        let lost = self.reader.on_timeout(now);
        self.hear(played, now);
        // Silence is asked first: a device that fell silent is heard to have stopped.
        if self.waits() && self.pointer_limit.is_some_and(|limit| limit <= now) {
            // The device does not answer: the pointer, and what is behind it.
            self.clear_outgoing();
        }
        if let Some(follower) = &mut self.follower {
            if let Some(event) = lost {
                follower.source(event);
            }
            let moves = match follower.status().following {
                // The engine moves the transport, or the device says where it stands.
                Following::Armed => false,
                // The transport stays with a device that plays. One that has started since it
                // was sent there has said from where.
                Following::Rolling => false,
                // With a freewheel that ends, the transport goes back where the device last
                // stated to be. One that does not end heeds no statement of a silent device.
                Following::Freewheeling { .. } => {
                    self.config.settings.freewheel == Freewheel::Unlimited
                }
                // The engine heeds no move of the device once the app has stopped it.
                Following::Disarmed => true,
            };
            if let Some(to) = self.moved_to.take()
                && moves
            {
                let seek = Command::Seek {
                    to,
                    at: At::NextBlock,
                };
                if self.queue(machine, seek, position.reachable()).is_err() {
                    self.losses.commands += Losses::refused(1);
                    self.moved_to = Some(to);
                }
            }
        }
        if let Some(follower) = &mut self.follower {
            if let Some(heard) = position.heard {
                let commands = follower.step(
                    machine.transport(),
                    heard,
                    position.next_block,
                    position.latency,
                    waiting(&self.own, machine),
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
        let ask = match &intent {
            Intent::Play => Some(Ask::Play),
            Intent::Stop => Some(Ask::Stop),
            Intent::Seek(beat) => Some(Ask::Locate(*beat)),
            _ => None,
        };
        if let Some(follower) = &mut self.follower {
            // What it answers for the transport is the app's own command, queued above, and what
            // it would ask of the device is `ask`, whatever the device does already.
            let waiting = waiting(&self.own, machine);
            let _ = follower.intent(intent, machine.transport(), next_block, waiting);
        }
        if let Some(ask) = ask {
            self.ask_device(ask);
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
    /// meanwhile wins over the one that waits to be given back.
    ///
    /// Messages still due stay due and can still be sent. Once you stop sending, and before you
    /// drop the value, call [`clear_outgoing`](Self::clear_outgoing), which counts them.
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

    /// Returns whether the following has ended, the app's tempo map and loop are in force,
    /// nothing of this value waits in the machine and no message is due. It can be dropped then.
    ///
    /// If you have stopped sending, call [`clear_outgoing`](Self::clear_outgoing). To know when
    /// to close the port the messages go to, ask [`has_outgoing`](Self::has_outgoing), which does
    /// not wait for the tempo and loop: without a sound card those can take as long as the
    /// program lives.
    ///
    /// The machine's part is as of the last [`poll`](Self::poll) or [`end`](Self::end).
    ///
    /// [`DeviceFollower`] has an example.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.is_finished && self.due.is_empty()
    }

    /// Returns when to [`poll`](Self::poll) next, if nothing else calls for it before: in 10 ms
    /// or sooner while following. Once ended it is `None`, but for a pointer that waits for the
    /// device to stop: then it is when the device is taken to have fallen silent, or when the
    /// pointer is given up, whichever comes first.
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
        let limit = self.pointer_limit.filter(|_| self.waits());
        let next = match &self.follower {
            Some(follower) => {
                let soon = now.checked_add(POLL_INTERVAL)?;
                let sooner = [self.reader.deadline(), follower.deadline(), limit];
                sooner.into_iter().flatten().fold(soon, Instant::min)
            }
            None => {
                let limit = limit?;
                self.reader.deadline().map_or(limit, |lost| lost.min(limit))
            }
        };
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
    /// It stays due until [`mark_sent`](Self::mark_sent), and nothing overtakes it: if the port
    /// refuses it, send it at a later call. Send all its packets in one call to a port that takes
    /// a call whole or not at all, as they are parts of one message.
    ///
    /// `None` can also mean that a message waits: [`has_outgoing`](Self::has_outgoing) says
    /// whether one does.
    ///
    /// Call [`clear_outgoing`](Self::clear_outgoing) when the port is gone, not when it is full,
    /// so that nothing is sent long after it was asked for; and after [`end`](Self::end), once you
    /// stop sending.
    ///
    /// # What is due
    ///
    /// After each play, stop or seek, what is due is made anew from the newest of them: a stop, if
    /// one was asked for and not sent, or a Song Position Pointer needs the device stopped; then
    /// a locate to the newest place not yet sent; then a play, if the device is to play
    /// afterwards. So at most three messages are due.
    ///
    /// The device is to play after a seek as the app last asked, or, if it has done something of
    /// its own since, as it does.
    ///
    /// A device that follows time code leaves a locate paused (RP-013 p.29 note 4), so a seek
    /// while it is to play is a locate and then a play. A play that comes while it is still
    /// locating waits for the end of the locate (RP-013 p.20).
    ///
    /// A Song Position Pointer may only be sent to a device that does not play (MIDI 1.0 p.29), so
    /// a seek while it is to play is a stop, the pointer and a play, and the pointer waits until
    /// the device is heard to have stopped, or has fallen silent. A device still heard to play
    /// 1 s after the stop was sent does not answer Machine Control: the pointer and the play are
    /// dropped and counted at the next poll. A beat that no pointer can state, before 0 or past
    /// 4095.75, is dropped and counted.
    ///
    /// A stop soon after a seek can leave a device that follows time code short of the place: it
    /// cancels a locate that is still under way, and nothing says when one is finished
    /// (RP-013 p.28).
    ///
    /// A play that is next is dropped when the device starts by itself.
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
    /// # use tutti_sync_midi::tutti_ump::{Group, Instant};
    /// # use tutti_sync_midi::tutti_universal_sysex::Recipient;
    /// # use tutti_sync_midi::tutti_universal_sysex::mtc::Rate;
    /// # let map = TempoMap::constant(Bpm::new(120.0).unwrap());
    /// # let transport =
    /// #     Transport::new(map, MeterMap::default(), SampleRate::HZ_48000, Samples::new(480));
    /// # let mut machine = Machine::new(transport);
    /// # let position = RenderPosition::new(Frame::ZERO, Samples::ZERO);
    /// let mut config = FollowConfig::midi_clock();
    /// config.control = Some(MachineControl::new(Recipient::AllCall, Group::MIN, Rate::Fps25));
    /// let (mut follower, _) = DeviceFollower::new(config, &mut machine, &position);
    /// follower.command(&mut machine, &position, Command::Play { at: At::NextBlock })?;
    ///
    /// let message = follower.outgoing().unwrap();
    /// // Send `message.packets`, and then, with the time they are sent for:
    /// follower.mark_sent(&message, Instant::from_micros(0));
    /// assert!(follower.outgoing().is_none());
    /// # Ok::<(), tutti_sync_midi::tutti_sync::tutti_timeline::CommandError>(())
    /// ```
    #[must_use]
    pub fn outgoing(&self) -> Option<Outgoing> {
        let control = self.config.control?;
        let due = self.due.first().filter(|_| !self.waits())?;
        Some(Outgoing {
            packets: self.packets(due.ask, control)?,
            number: due.number,
        })
    }

    /// Says that `sent` was taken by the port, to be sent at `at`, so that it is not due any
    /// more. Returns whether a [`poll`](Self::poll) is due for it.
    ///
    /// A Song Position Pointer sets the position of who receives it, whether that says so or not.
    /// A device that then starts with Start, not Continue, goes to the beginning, and the
    /// transport with it.
    ///
    /// While following, the transport goes where the device says, and a clock device that does
    /// not play is taken to say the pointer. A time code device that falls silent without stating
    /// its new place leaves the transport where it last stated to be. The transport goes where
    /// the device was sent without a word from it after a stop of the app, which follows no
    /// device, and while it rolls on for good without a silent one ([`Freewheel::Unlimited`]). It
    /// stays with a device that plays.
    ///
    /// If a newer message has taken the place of `sent` meanwhile, the newer one stays due.
    ///
    /// [`outgoing`](Self::outgoing) has an example.
    pub fn mark_sent(&mut self, sent: &Outgoing, at: Instant) -> bool {
        let Some(index) = self.due.iter().position(|due| due.number == sent.number) else {
            return false;
        };
        let clock = self.config.source == FollowSource::MidiClock;
        match self.due.remove(index).ask {
            Ask::Stop => {
                self.has_sent_stop = true;
                if clock {
                    self.pointer_limit = at.checked_add(ANSWER);
                }
                false
            }
            Ask::Locate(beat) => self.located(beat, at),
            // Until it is heard to, a device that was told to play is taken to play.
            Ask::Play => {
                self.motion_asked = Some(true);
                false
            }
        }
    }

    /// Takes out all that is due, in order, a message that would still wait included. None of it
    /// is counted as lost, or taken as sent.
    ///
    /// It is for a configuration that drives another device: call it before
    /// [`set_config`](Self::set_config), and send what it returns to the old one, which a stop
    /// asked for just before must still reach. A Song Position Pointer in it is meant to follow
    /// its stop at once. Like [`clear_outgoing`](Self::clear_outgoing) it forgets what was asked
    /// of the device.
    ///
    /// # Examples
    ///
    /// ```
    /// # use tutti_sync_midi::{DeviceFollower, FollowConfig, MachineControl, RenderPosition};
    /// # use tutti_sync_midi::tutti_sync::tutti_timeline::tutti_music::MeterMap;
    /// # use tutti_sync_midi::tutti_sync::tutti_timeline::tutti_tempo::TempoMap;
    /// # use tutti_sync_midi::tutti_sync::tutti_timeline::{At, Command, Machine, StopMode, Transport};
    /// # use tutti_sync_midi::tutti_sync::tutti_units::{Bpm, Frame, SampleRate, Samples};
    /// # use tutti_sync_midi::tutti_ump::Group;
    /// # use tutti_sync_midi::tutti_universal_sysex::Recipient;
    /// # use tutti_sync_midi::tutti_universal_sysex::mtc::Rate;
    /// # let map = TempoMap::constant(Bpm::new(120.0).unwrap());
    /// # let transport =
    /// #     Transport::new(map, MeterMap::default(), SampleRate::HZ_48000, Samples::new(480));
    /// # let mut machine = Machine::new(transport);
    /// # let position = RenderPosition::new(Frame::ZERO, Samples::ZERO);
    /// let mut config = FollowConfig::midi_clock();
    /// config.control = Some(MachineControl::new(Recipient::AllCall, Group::MIN, Rate::Fps25));
    /// let (mut follower, _) =
    ///     DeviceFollower::new(config.clone(), &mut machine, &position);
    /// let stop = Command::Stop { at: At::NextBlock, mode: StopMode::Pause };
    /// follower.command(&mut machine, &position, stop)?;
    ///
    /// let rest = follower.take_outgoing();
    /// assert_eq!(rest.len(), 1); // Send these to the old device.
    /// config.control = None;
    /// let _ = follower.set_config(config, &mut machine, &position);
    /// assert_eq!(follower.losses().messages.refused, 0);
    /// # Ok::<(), tutti_sync_midi::tutti_sync::tutti_timeline::CommandError>(())
    /// ```
    #[must_use = "the messages are still to be sent"]
    pub fn take_outgoing(&mut self) -> ArrayVec<Outgoing, DUE> {
        let Some(control) = self.config.control else {
            return ArrayVec::new();
        };
        let taken = self.due.iter().filter_map(|due| {
            Some(Outgoing {
                packets: self.packets(due.ask, control)?,
                number: due.number,
            })
        });
        let taken = taken.collect();
        self.due.clear();
        // What the app asked for is no more for this device.
        self.motion_asked = None;
        taken
    }

    /// Returns whether a message is due, one that waits included.
    ///
    /// Once the following has ended and this is `false`, the port the messages go to can be
    /// closed.
    ///
    /// # Examples
    ///
    /// ```
    /// # use tutti_sync_midi::{DeviceFollower, FollowConfig, RenderPosition};
    /// # use tutti_sync_midi::tutti_sync::tutti_timeline::tutti_music::MeterMap;
    /// # use tutti_sync_midi::tutti_sync::tutti_timeline::tutti_tempo::TempoMap;
    /// # use tutti_sync_midi::tutti_sync::tutti_timeline::{Machine, Transport};
    /// # use tutti_sync_midi::tutti_sync::tutti_units::{Bpm, Frame, SampleRate, Samples};
    /// # let map = TempoMap::constant(Bpm::new(120.0).unwrap());
    /// # let transport =
    /// #     Transport::new(map, MeterMap::default(), SampleRate::HZ_48000, Samples::new(480));
    /// # let mut machine = Machine::new(transport);
    /// # let position = RenderPosition::new(Frame::ZERO, Samples::ZERO);
    /// let (follower, _) =
    ///     DeviceFollower::new(FollowConfig::midi_clock(), &mut machine, &position);
    /// assert!(!follower.has_outgoing());
    /// ```
    #[must_use]
    pub fn has_outgoing(&self) -> bool {
        !self.due.is_empty()
    }

    /// Drops every message that is due, and counts each in
    /// [`losses().messages`](FollowerLosses::messages).
    ///
    /// [`outgoing`](Self::outgoing) says when to call it. [`port_closed`](Self::port_closed) and
    /// [`set_config`](Self::set_config) do the same.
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
    /// # use tutti_sync_midi::tutti_universal_sysex::mtc::Rate;
    /// # let map = TempoMap::constant(Bpm::new(120.0).unwrap());
    /// # let transport =
    /// #     Transport::new(map, MeterMap::default(), SampleRate::HZ_48000, Samples::new(480));
    /// # let mut machine = Machine::new(transport);
    /// # let position = RenderPosition::new(Frame::ZERO, Samples::ZERO);
    /// let mut config = FollowConfig::midi_clock();
    /// config.control = Some(MachineControl::new(Recipient::AllCall, Group::MIN, Rate::Fps25));
    /// let (mut follower, _) = DeviceFollower::new(config, &mut machine, &position);
    /// follower.command(&mut machine, &position, Command::Play { at: At::NextBlock })?;
    ///
    /// // The port it was to be sent to is gone.
    /// follower.clear_outgoing();
    /// assert!(follower.outgoing().is_none());
    /// assert_eq!(follower.losses().messages.refused, 1);
    /// # Ok::<(), tutti_sync_midi::tutti_sync::tutti_timeline::CommandError>(())
    /// ```
    pub fn clear_outgoing(&mut self) {
        let dropped = self.due.len() as u64;
        self.due.clear();
        self.losses.messages += Losses::refused(dropped);
        // What the app asked for did not reach the device.
        self.motion_asked = None;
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
    /// # use tutti_sync_midi::tutti_universal_sysex::mtc::Rate;
    /// # let map = TempoMap::constant(Bpm::new(120.0).unwrap());
    /// # let transport =
    /// #     Transport::new(map, MeterMap::default(), SampleRate::HZ_48000, Samples::new(480));
    /// # let mut machine = Machine::new(transport);
    /// # let position = RenderPosition::new(Frame::ZERO, Samples::ZERO);
    /// let mut config = FollowConfig::midi_clock();
    /// config.control = Some(MachineControl::new(Recipient::AllCall, Group::MIN, Rate::Fps25));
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

    /// Whether the next message is a pointer that may not be sent yet.
    fn waits(&self) -> bool {
        self.config.source == FollowSource::MidiClock
            && self.reader.source_plays()
            && self
                .due
                .first()
                .is_some_and(|due| matches!(due.ask, Ask::Locate(_)))
    }

    /// The device was sent to `beat`. Returns whether a poll is due for it.
    fn located(&mut self, beat: Beat, at: Instant) -> bool {
        let mut beat = beat;
        let mut events = None;
        if self.config.source == FollowSource::MidiClock {
            // Only a beat that a pointer can state is due.
            let Some(sixteenth) = sixteenth(beat) else {
                return false;
            };
            beat = Beat::new(f64::from(sixteenth.get()) / 4.0);
            events = Some(self.reader.point(sixteenth, at));
        } else {
            self.has_sent_stop = true;
        }
        let Some(follower) = &mut self.follower else {
            return false;
        };
        for event in events.into_iter().flatten() {
            follower.source(event);
        }
        // The engine heeds no move of the source once the app has stopped it, and a stop of the
        // app before the next poll drops one it has heeded: the poll asks which it is.
        self.moved_to = Some(beat);
        true
    }

    /// Takes note of what the device did of its own, by `now`, from whether it played before.
    fn hear(&mut self, played: bool, now: Instant) {
        let plays = self.reader.source_plays();
        if plays == played {
            return;
        }
        if plays {
            self.has_sent_stop = false;
            self.motion_asked = None;
            // A pointer waits no longer for a device that has started again than for one that
            // was told to stop.
            if self.waits() {
                self.pointer_limit = now.checked_add(ANSWER);
            }
            // It has started by itself: it needs no play. One behind a stop or a locate does.
            if self.due.first().is_some_and(|due| due.ask == Ask::Play) {
                self.due.remove(0);
            }
        } else if !self.has_sent_stop {
            self.motion_asked = None;
        }
    }

    /// Makes what is due anew, after the app has asked `asked` of the device.
    fn ask_device(&mut self, asked: Ask) {
        match asked {
            Ask::Play => self.motion_asked = Some(true),
            Ask::Stop => self.motion_asked = Some(false),
            Ask::Locate(_) => {}
        }
        if self.config.control.is_none() {
            return;
        }
        let clock = self.config.source == FollowSource::MidiClock;
        let plays = self.reader.source_plays();
        let pending_stop = self.due.iter().find(|due| due.ask == Ask::Stop).copied();
        let pending_play = self.due.iter().find(|due| due.ask == Ask::Play).copied();
        let mut locate = self
            .due
            .iter()
            .find(|due| matches!(due.ask, Ask::Locate(_)))
            .copied();
        if let Ask::Locate(beat) = asked {
            if clock && sixteenth(beat).is_none() {
                self.losses.messages += Losses::refused(1);
                locate = None;
            } else {
                locate = Some(self.due_for(asked));
            }
        }
        // What is still due says more than what the app asked before it.
        let wants_play = match asked {
            Ask::Play => true,
            Ask::Stop => false,
            Ask::Locate(_) if pending_play.is_some() => true,
            Ask::Locate(_) if pending_stop.is_some() => false,
            Ask::Locate(_) => self.motion_asked.unwrap_or(plays),
        };
        // A pointer is heeded by a stopped device only.
        let pointer = clock && locate.is_some();
        let stops = match asked {
            Ask::Stop => true,
            Ask::Play => pointer && (plays || pending_stop.is_some()),
            Ask::Locate(_) if wants_play => pointer,
            Ask::Locate(_) => pending_stop.is_some() || pointer && plays,
        };
        let starts = wants_play
            && match asked {
                Ask::Locate(_) => locate.is_some() || pending_play.is_some(),
                _ => true,
            };
        let stop = stops.then(|| pending_stop.unwrap_or_else(|| self.due_for(Ask::Stop)));
        let play = starts.then(|| pending_play.unwrap_or_else(|| self.due_for(Ask::Play)));
        // One of each, so they fit.
        self.due = [stop, locate, play].into_iter().flatten().collect();
    }

    /// A message for `ask`, told apart from every earlier one.
    fn due_for(&mut self, ask: Ask) -> Due {
        self.due_count += 1;
        Due {
            ask,
            number: self.due_count,
        }
    }

    /// The packets that say `ask`, or `None` if it cannot be said.
    fn packets(&self, ask: Ask, control: MachineControl) -> Option<ArrayVec<Ump, PACKETS>> {
        let command = match (ask, self.config.source) {
            (Ask::Play, _) => Control::DeferredPlay,
            (Ask::Stop, _) => Control::Stop,
            (Ask::Locate(beat), FollowSource::MidiClock) => {
                let pointer = SystemMessage::Common(Common::SongPositionPointer(sixteenth(beat)?));
                let mut packets = ArrayVec::new();
                packets.push(Ump::from(Message::System(control.group, pointer)));
                return Some(packets);
            }
            (Ask::Locate(beat), FollowSource::TimeCode { start }) => {
                let rate = self.stated_rate.unwrap_or(control.rate);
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

/// The frame on which the last of the commands `own` that still wait takes effect.
fn waiting(own: &[CommandId], machine: &Machine) -> Option<Frame> {
    own.iter().filter_map(|&id| machine.command_frame(id)).max()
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
