use tutti_sync::tutti_timeline::Transport;
use tutti_sync::tutti_units::{Real, Seconds};
use tutti_sync::{Ask, Follower};
use tutti_universal_sysex::machine_control::{
    Command, CommandError, Commands, Group, Items, Locate, Position, Reassembler, Segment,
    Sequence, Subframes, TimeLabel,
};
use tutti_universal_sysex::mtc::{Labels, Rate, TimeCode};
use tutti_universal_sysex::universal::RealTime;
use tutti_universal_sysex::{Addressed, DeviceId, Read, Recipient, Universal};

use crate::origin;

/// What a controller asks of your program by MIDI Machine Control.
///
/// See [`MmcReader`] for an example.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub enum MmcRequest {
    /// STOP.
    Stop,
    /// PLAY or DEFERRED PLAY. A locate takes effect at once, so there is none to wait for.
    Play,
    /// PAUSE. Another one does not ask to play again.
    Pause,
    /// LOCATE \[TARGET\]: go to this time from the start of the app's song.
    Locate(Seconds),
    /// FAST FORWARD.
    FastForward,
    /// REWIND.
    Rewind,
    /// RECORD STROBE: punch in.
    RecordStrobe,
    /// RECORD EXIT: punch out.
    RecordExit,
    /// RECORD PAUSE.
    RecordPause,
    /// MMC RESET. The reader has left its groups.
    Reset,
}

/// Reads the buttons of a controller that speaks MIDI Machine Control, such as play and stop on a
/// remote control.
///
/// Give it each System Exclusive message of the input, and it returns [`MmcRequest`]s. Your program
/// acts on them as it sees fit. A message is for you if it is addressed to your *Device ID* (the
/// number that tells devices apart), to all devices (`7F`), or to a group you have been put in.
///
/// To send commands the other way, to the device you follow, use [`mmc_commands`].
///
/// # Examples
///
/// A DEFERRED PLAY for device 01:
///
/// ```
/// use tutti_sync_midi::{MmcReader, MmcRequest};
/// use tutti_sync_midi::tutti_sync::tutti_ump::sysex7;
/// use tutti_sync_midi::tutti_universal_sysex::{DeviceId, read};
/// use tutti_sync_midi::tutti_universal_sysex::mtc::Labels;
///
/// let midnight = Labels { hours: 0, minutes: 0, seconds: 0, frames: 0 };
/// let mut reader = MmcReader::new(DeviceId::new(1).unwrap(), midnight);
///
/// let bytes = [0xF0, 0x7F, 0x01, 0x06, 0x03, 0xF7];
/// let message = read(sysex7::Message::try_from(&bytes[..]).unwrap());
/// assert!(reader.message(&message).eq([MmcRequest::Play]));
/// ```
///
/// # Time code and Machine Control
///
/// If your program also follows time code from this controller, the time code drives the transport,
/// and the program does not act on these requests as well.
///
/// # Echoes
///
/// A command says where it goes and not where it came from. So a port that sends back what it is
/// given hands this reader your own commands, if they were addressed to it or to `7F`. The reader
/// keeps no record of what was sent and drops nothing by its age.
///
/// One rule needs no record: **what the user does is sent, and what is received is acted on and
/// never sent on.** So no loop sustains itself. Of an echo, Play and Stop change nothing and a
/// Locate repeats the place just gone to.
///
/// Either of two things removes the echo altogether: send to the other machine's own Device ID
/// rather than `7F`, one this reader does not have; or do not send to the port that echoes. Without
/// them one case is left: an echo that comes after a further command of the user's acts late. Play
/// and then Stop at once may start again, until the echo of the Stop.
///
/// # Specification
///
/// The commands are those of RP-013 (MIDI Machine Control). The reader answers nothing: this is
/// *open loop*, RP-013's Guideline Minimum Set #1. A controller that expects an answer takes the
/// loop for open after 2 s.
///
/// A command string sent in pieces with COMMAND SEGMENT is put together first. A command that gives
/// no request and is not one the reader keeps for itself (GROUP, COMMAND SEGMENT) is counted, as is
/// one in error: [`ignored`](Self::ignored).
#[derive(Debug)]
pub struct MmcReader {
    origin: Labels,
    device: Device,
    segments: Reassembler<Command>,
}

/// Who this device answers to, and what it has passed over.
#[derive(Clone, Copy, Debug)]
struct Device {
    id: DeviceId,
    /// Bit `n`: it is in group `n`.
    groups: u128,
    ignored: u64,
}

impl MmcReader {
    /// Creates a reader for the device `id`, whose locates are counted from the time code `origin`,
    /// the one at beat 0.
    ///
    /// Numbers of `origin` out of range are taken in: hours, minutes and seconds are clamped,
    /// frames counted on.
    ///
    /// See [`MmcReader`] for an example.
    #[must_use]
    pub fn new(id: DeviceId, origin: Labels) -> Self {
        Self {
            origin,
            device: Device {
                id,
                groups: 0,
                ignored: 0,
            },
            segments: Reassembler::new(),
        }
    }

    /// Changes the time code at beat 0, which the locates from now on are counted from.
    ///
    /// Numbers of `origin` out of range are taken in: hours, minutes and seconds are clamped,
    /// frames counted on.
    ///
    /// # Examples
    ///
    /// The same LOCATE, to 2 seconds at 25 frames a second, before and after the change:
    ///
    /// ```
    /// use tutti_sync_midi::{MmcReader, MmcRequest};
    /// use tutti_sync_midi::tutti_sync::tutti_ump::sysex7;
    /// use tutti_sync_midi::tutti_sync::tutti_units::Seconds;
    /// use tutti_sync_midi::tutti_universal_sysex::{DeviceId, read};
    /// use tutti_sync_midi::tutti_universal_sysex::mtc::Labels;
    ///
    /// let midnight = Labels { hours: 0, minutes: 0, seconds: 0, frames: 0 };
    /// let mut reader = MmcReader::new(DeviceId::new(1).unwrap(), midnight);
    ///
    /// // LOCATE [TARGET] 00:00:02:00; `0x20` marks 25 frames a second.
    /// let bytes = [0xF0, 0x7F, 0x01, 0x06, 0x44, 0x06, 0x01, 0x20, 0, 2, 0, 0, 0xF7];
    /// let message = read(sysex7::Message::try_from(&bytes[..]).unwrap());
    /// let locate = |seconds| [MmcRequest::Locate(Seconds::new(seconds))];
    /// assert!(reader.message(&message).eq(locate(2.0)));
    ///
    /// reader.set_origin(Labels { seconds: 1, ..midnight });
    /// assert!(reader.message(&message).eq(locate(1.0)));
    /// ```
    pub fn set_origin(&mut self, origin: Labels) {
        self.origin = origin;
    }

    /// Takes a System Exclusive message, as [`tutti_universal_sysex::read`] gives it, and returns
    /// what it asks, in the order of its commands.
    ///
    /// A message that is not a Machine Control Command, or is for another device, asks nothing.
    /// What the message does to the reader (groups, counts) is done by this call, whether or not
    /// the requests are read.
    ///
    /// See [`MmcReader`] for an example.
    pub fn message<'a>(&'a mut self, message: &'a Read) -> MmcRequests<'a> {
        let origin = self.origin;
        let commands = match message {
            Read::Universal(Addressed {
                device_id,
                message: Universal::RealTime(RealTime::MachineControl(commands)),
            }) if self.device.is(*device_id) => match commands.iter().next() {
                Some(Command::CommandSegment(segment)) => self.segment(segment),
                first => {
                    self.normal(first);
                    for command in commands.iter() {
                        self.device.apply(Ok(command), self.origin);
                    }
                    Source::Whole(commands.iter())
                }
            },
            Read::MachineControlErrors {
                device_id,
                commands,
            } if self.device.is(*device_id) => {
                match commands.iter().next() {
                    Some(Ok(first)) => self.normal(Some(first)),
                    _ => self.segments.cancel(),
                }
                for command in commands.iter() {
                    self.device.apply(command, self.origin);
                }
                Source::Read(commands.iter())
            }
            _ => Source::None,
        };
        MmcRequests { commands, origin }
    }

    /// Returns how many commands have been passed over: those that give no request and those
    /// in error. It does not go down.
    #[must_use]
    pub fn ignored(&self) -> u64 {
        self.device.ignored
    }

    /// A message that is no segment ends a segmented string, unless it is WAIT or RESUME
    /// (RP-013, COMMAND SEGMENT).
    fn normal(&mut self, first: Option<Command>) {
        if !matches!(first, Some(Command::Wait | Command::Resume)) {
            self.segments.cancel();
        }
    }

    fn segment(&mut self, segment: Segment) -> Source<'_> {
        match self.segments.push(segment) {
            Ok(Some(commands)) => {
                for command in commands.clone() {
                    self.device.apply(command, self.origin);
                }
                Source::Read(commands)
            }
            Ok(None) => Source::None,
            Err(_) => {
                self.device.pass_over();
                Source::None
            }
        }
    }
}

impl Device {
    fn is(self, recipient: Recipient) -> bool {
        match recipient {
            Recipient::AllCall => true,
            Recipient::Device(to) => to == self.id || self.groups & bit(to) != 0,
        }
    }

    fn pass_over(&mut self) {
        self.ignored = self.ignored.saturating_add(1);
    }

    /// What a command does to the reader itself.
    fn apply(&mut self, command: Result<Command, CommandError>, origin: Labels) {
        match command {
            Ok(Command::Group(group)) => self.group(group),
            Ok(Command::MmcReset) => self.groups = 0,
            Ok(command) if request(command, origin).is_some() => {}
            _ => self.pass_over(),
        }
    }

    fn group(&mut self, group: Group) {
        let me = |listed: &Sequence<Recipient>| {
            listed
                .iter()
                .any(|to| to == Recipient::AllCall || to == Recipient::Device(self.id))
        };
        match group {
            Group::Assign { group, devices } if me(&devices) => self.groups |= bit(group),
            Group::DisAssign { group, devices } if me(&devices) => match group {
                Recipient::AllCall => self.groups = 0,
                Recipient::Device(group) => self.groups &= !bit(group),
            },
            _ => {}
        }
    }
}

/// A device ID is at most `7E`.
fn bit(id: DeviceId) -> u128 {
    1 << id.get()
}

fn request(command: Command, origin: Labels) -> Option<MmcRequest> {
    Some(match command {
        Command::Stop => MmcRequest::Stop,
        Command::Play | Command::DeferredPlay => MmcRequest::Play,
        Command::Pause => MmcRequest::Pause,
        Command::FastForward => MmcRequest::FastForward,
        Command::Rewind => MmcRequest::Rewind,
        Command::RecordStrobe => MmcRequest::RecordStrobe,
        Command::RecordExit => MmcRequest::RecordExit,
        Command::RecordPause => MmcRequest::RecordPause,
        Command::MmcReset => MmcRequest::Reset,
        // A blank target was never given a time.
        Command::Locate(Locate::Target(target)) if !target.label.is_blank() => {
            let time = target.label.time_code();
            let frames = origin::frames(time) as f64 + f64::from(target.subframes.get()) / 100.0;
            MmcRequest::Locate(origin::time(origin, frames, time.rate()))
        }
        _ => return None,
    })
}

/// The commands a message's requests are still to be read from.
#[derive(Debug)]
enum Source<'a> {
    None,
    /// A message's own, all of them sound.
    Whole(Items<'a, Command>),
    /// A string with errors, or one put together from segments.
    Read(Commands<'a>),
}

/// The requests of one message, in order, from [`MmcReader::message`].
///
/// See [`MmcReader`] for an example.
#[derive(Debug)]
pub struct MmcRequests<'a> {
    commands: Source<'a>,
    origin: Labels,
}

impl Iterator for MmcRequests<'_> {
    type Item = MmcRequest;

    fn next(&mut self) -> Option<MmcRequest> {
        let origin = self.origin;
        match &mut self.commands {
            Source::None => None,
            Source::Whole(commands) => commands.find_map(|command| request(command, origin)),
            Source::Read(commands) => commands.find_map(|command| request(command.ok()?, origin)),
        }
    }
}

/// Returns the Machine Control Command that says to the other device what a [`Follower`] asks of
/// it.
///
/// The [`Ask`] comes from [`Reply::ask`](tutti_sync::Reply::ask). Address the result with
/// [`Sequence::payload`](tutti_universal_sysex::machine_control::Sequence::payload).
///
/// `origin` is the time code at beat 0, and `rate` the frame rate to label times with.
///
/// # Examples
///
/// Beat 4 at 120 bpm is 2 seconds in, which is frame 50 at 25 frames a second:
///
/// ```
/// use tutti_sync_midi::mmc_commands;
/// use tutti_sync_midi::tutti_sync::{Ask, FollowSettings, Follower};
/// use tutti_sync_midi::tutti_sync::tutti_timeline::Transport;
/// use tutti_sync_midi::tutti_sync::tutti_timeline::tutti_music::MeterMap;
/// use tutti_sync_midi::tutti_sync::tutti_timeline::tutti_tempo::TempoMap;
/// use tutti_sync_midi::tutti_sync::tutti_units::{Beat, Bpm, SampleRate, Samples};
/// use tutti_sync_midi::tutti_universal_sysex::machine_control::{Command, Locate};
/// use tutti_sync_midi::tutti_universal_sysex::mtc::{Labels, Rate, TimeCode};
///
/// let map = TempoMap::constant(Bpm::new(120.0).unwrap());
/// let transport = Transport::new(map, MeterMap::default(), SampleRate::HZ_48000, Samples::new(512));
/// let follower = Follower::new(FollowSettings::TIME_CODE);
/// let midnight = Labels { hours: 0, minutes: 0, seconds: 0, frames: 0 };
///
/// let ask = Ask::Locate(Beat::new(4.0));
/// let commands = mmc_commands(ask, &follower, &transport, midnight, Rate::Fps25);
/// let Some(Command::Locate(Locate::Target(target))) = commands.iter().next() else {
///     panic!("a locate");
/// };
/// assert_eq!(target.label.time_code(), TimeCode::from_frame_count(50, Rate::Fps25));
/// ```
///
/// # Specification
///
/// [`Ask::Play`] is DEFERRED PLAY, which RP-013 recommends where one play command is used, and
/// [`Ask::Stop`] is STOP. [`Ask::Locate`] is LOCATE \[TARGET\] to the time code of the beat:
/// `origin` plus the beat's time in your tempo map, as a label of `rate` with subframes.
///
/// That map is the follower's ([`app_tempo_map`](Follower::app_tempo_map)), not the one `transport`
/// has, which while following runs at the source's speed.
#[must_use]
pub fn mmc_commands(
    ask: Ask,
    follower: &Follower,
    transport: &Transport,
    origin: Labels,
    rate: Rate,
) -> Sequence<Command> {
    let command = match ask {
        Ask::Play => Command::DeferredPlay,
        Ask::Stop => Command::Stop,
        Ask::Locate(beat) => {
            let time = follower.app_tempo_map(transport).seconds_at(beat);
            let frames = origin::origin_frames(origin, rate) as f64
                + time.get() / origin::frame_seconds(rate);
            Command::Locate(Locate::Target(position(frames, rate)))
        }
    };
    let mut commands = Sequence::new();
    // One command of at most eight bytes fits an empty list.
    let _ = commands.push(&command);
    commands
}

/// The time code `frames` from midnight, to the nearest subframe, within the day.
fn position(frames: f64, rate: Rate) -> Position {
    let subframes = (Real::round(frames * 100.0) as i64).rem_euclid(origin::day(rate) * 100);
    let whole = (subframes / 100).unsigned_abs();
    let part = (subframes % 100).unsigned_abs() as u8;
    Position {
        label: TimeLabel::new(TimeCode::from_frame_count(whole, rate)),
        subframes: Subframes::new(part).unwrap_or(const { Subframes::new(0).unwrap() }),
    }
}
