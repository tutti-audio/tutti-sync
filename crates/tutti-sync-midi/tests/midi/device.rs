//! A `DeviceFollower` on a real `Machine`, with constructed instants.
//!
//! 48 kHz, blocks and latency of 480 frames, which are 10 ms, and an output delay of 20 ms: block
//! `n` starts with frame `480 n`, is rendered at `10 n` ms and is heard at `10 n + 20` ms. The app
//! is at 120 bpm unless a test says otherwise.

use tutti_sync_midi::tutti_midi1::U14;
use tutti_sync_midi::tutti_midi1::system::{Common, Message as System, RealTime};
use tutti_sync_midi::tutti_sync::tutti_timeline::tutti_music::MeterMap;
use tutti_sync_midi::tutti_sync::tutti_timeline::tutti_tempo::TempoMap;
use tutti_sync_midi::tutti_sync::tutti_timeline::{
    At, Command, LoopRegion, Machine, PlayState, Position, StopMode, Transport,
};
use tutti_sync_midi::tutti_sync::tutti_units::{Beat, Bpm, Frame, SampleRate, Samples};
use tutti_sync_midi::tutti_sync::{Following, Heard};
use tutti_sync_midi::tutti_ump::{Group, Instant, Message, Ump};
use tutti_sync_midi::tutti_universal_sysex::mtc::{Rate, TimeCode};
use tutti_sync_midi::tutti_universal_sysex::{DeviceId, Recipient};
use tutti_sync_midi::{
    CommandRoute, DeviceFollower, FollowConfig, MachineControl, Outgoing, Polled, RenderPosition,
};

use crate::mtc::labels;

pub(crate) const BLOCK: u64 = 480;

/// A clock every 25 ms is 100 bpm.
pub(crate) const AT_100: u64 = 25_000;
/// A clock every 16 667 µs is 150 bpm.
pub(crate) const AT_150: u64 = 16_667;

pub(crate) fn frame(n: u64) -> Frame {
    Frame::new(n)
}

pub(crate) fn at_ms(ms: u64) -> Instant {
    Instant::from_micros(ms * 1_000)
}

pub(crate) fn map(tempo: f64) -> TempoMap {
    TempoMap::constant(Bpm::new(tempo).unwrap())
}

pub(crate) fn region(start: f64, end: f64) -> Option<LoopRegion> {
    LoopRegion::new(Beat::new(start), Beat::new(end))
}

pub(crate) fn tempo(tempo: f64) -> Command {
    Command::Tempo {
        map: map(tempo),
        at: At::NextBlock,
    }
}

pub(crate) fn play() -> Command {
    Command::Play { at: At::NextBlock }
}

pub(crate) fn stop() -> Command {
    Command::Stop {
        at: At::NextBlock,
        mode: StopMode::Pause,
    }
}

pub(crate) fn seek(beat: f64) -> Command {
    Command::Seek {
        to: Beat::new(beat),
        at: At::NextBlock,
    }
}

fn system(message: System) -> Ump {
    Ump::from(Message::System(Group::MIN, message))
}

pub(crate) fn real_time(message: RealTime) -> Ump {
    system(System::RealTime(message))
}

pub(crate) fn pointer(sixteenth: u16) -> Ump {
    system(System::Common(Common::SongPositionPointer(
        U14::new(sixteenth).unwrap(),
    )))
}

/// Quarter Frame `n` of time code that runs from midnight at 25 frames a second.
fn quarter_frame(n: u64) -> Ump {
    let time = TimeCode::from_frame_count(2 * (n / 8), Rate::Fps25);
    let piece = time.quarter_frames().frames()[(n % 8) as usize];
    system(System::Common(Common::QuarterFrame(piece)))
}

/// The bytes of the System Exclusive message in `packets`, without its start and end.
fn payload(packets: &[Ump]) -> Vec<u8> {
    packets
        .iter()
        .flat_map(|packet| {
            let Ok(Message::SysEx7(_, packet)) = Message::try_from(*packet) else {
                panic!("not System Exclusive: {packet:?}");
            };
            packet.bytes().to_vec()
        })
        .collect()
}

/// An app, and what its device sends at what time.
pub(crate) struct Rig {
    pub(crate) machine: Machine,
    /// The number of the next block.
    pub(crate) block: u64,
    pub(crate) latency: u64,
    pub(crate) has_sound_card: bool,
    /// What the device has yet to send, in order, with its time in microseconds.
    sending: std::collections::VecDeque<(u64, Ump)>,
    /// What the follower refused for good, as the polls said it.
    pub(crate) refused: Vec<Command>,
    pub(crate) has_changed: bool,
}

impl Rig {
    pub(crate) fn new(tempo: f64) -> Self {
        let transport = Transport::new(
            map(tempo),
            MeterMap::default(),
            SampleRate::HZ_48000,
            Samples::new(BLOCK as usize),
        );
        Self {
            machine: Machine::new(transport),
            block: 0,
            latency: BLOCK,
            has_sound_card: true,
            sending: std::collections::VecDeque::new(),
            refused: Vec::new(),
            has_changed: false,
        }
    }

    pub(crate) fn position_now(&self) -> RenderPosition {
        let next_block = frame(self.block * BLOCK);
        let heard = self.has_sound_card.then(|| Heard {
            frame: next_block,
            at: at_ms(10 * self.block + 20),
        });
        RenderPosition::new(next_block, Samples::new(self.latency as usize)).with_heard(heard)
    }

    pub(crate) fn now(&self) -> Instant {
        at_ms(10 * self.block)
    }

    /// Where the song is at the first frame not yet rendered.
    pub(crate) fn song(&self) -> Position {
        self.machine
            .transport()
            .position_at(frame(self.block * BLOCK))
    }

    pub(crate) fn state(&self) -> PlayState {
        self.song().state
    }

    pub(crate) fn beat(&self) -> f64 {
        self.song().beat.get()
    }

    pub(crate) fn tempo(&self) -> f64 {
        self.song().tempo.get()
    }

    /// Whether the tempo is the device's 150 bpm, give or take the correction of the position.
    pub(crate) fn is_at_150(&self) -> bool {
        (self.tempo() - 150.0).abs() <= 3.0
    }

    pub(crate) fn loop_region(&self) -> Option<LoopRegion> {
        self.machine.transport().loop_region()
    }

    /// Gives `command` to the machine, without a follower.
    pub(crate) fn give(&mut self, command: Command) {
        let from = frame(self.block * BLOCK + self.latency);
        self.machine.command(command, from).unwrap();
    }

    pub(crate) fn follow(&mut self, config: FollowConfig) -> DeviceFollower {
        let position = self.position_now();
        DeviceFollower::new(config, &mut self.machine, &position).0
    }

    pub(crate) fn follow_clock(&mut self) -> DeviceFollower {
        self.follow(FollowConfig::midi_clock())
    }

    pub(crate) fn command(
        &mut self,
        follower: &mut DeviceFollower,
        command: Command,
    ) -> CommandRoute {
        let position = self.position_now();
        follower
            .command(&mut self.machine, &position, command)
            .unwrap()
    }

    pub(crate) fn end(&mut self, follower: &mut DeviceFollower) {
        let position = self.position_now();
        follower.end(&mut self.machine, &position);
    }

    pub(crate) fn set_config(&mut self, follower: &mut DeviceFollower) {
        let position = self.position_now();
        let _ = follower.set_config(FollowConfig::midi_clock(), &mut self.machine, &position);
    }

    /// The device sends `packet` at `micros`.
    pub(crate) fn send_at(&mut self, micros: u64, packet: Ump) {
        let after = self.sending.partition_point(|(time, _)| *time <= micros);
        self.sending.insert(after, (micros, packet));
    }

    /// The device sends `count` clocks, `period` microseconds apart, from now on.
    pub(crate) fn send_clocks(&mut self, count: u64, period: u64) {
        let from = self.now().as_micros();
        for n in 0..count {
            self.send_at(from + n * period, real_time(RealTime::TimingClock));
        }
    }

    /// The device sends Start and then clocks.
    pub(crate) fn send_start(&mut self, count: u64, period: u64) {
        self.send_at(self.now().as_micros(), real_time(RealTime::Start));
        self.send_clocks(count, period);
    }

    /// Hands over what the device has sent by now, and polls.
    pub(crate) fn poll(&mut self, follower: &mut DeviceFollower) -> Polled {
        let now = self.now();
        while let Some((micros, packet)) = self.sending.front().copied() {
            if micros > now.as_micros() {
                break;
            }
            self.sending.pop_front();
            follower.receive(packet, Instant::from_micros(micros));
        }
        let position = self.position_now();
        let polled = follower.poll(&mut self.machine, &position, now);
        self.has_changed |= polled.has_changed;
        if let Some(error) = polled.refused.clone() {
            self.refused.push(error.into_command());
        }
        polled
    }

    /// Renders the next block, without a follower.
    pub(crate) fn render_block(&mut self) {
        let end = frame((self.block + 1) * BLOCK);
        while let Some(due) = self.machine.deadline().filter(|due| *due < end) {
            self.machine.advance(due);
        }
        self.block += 1;
    }

    pub(crate) fn render(&mut self, blocks: u64) {
        for _ in 0..blocks {
            self.render_block();
        }
    }

    /// Polls and renders, block by block, up to block `end`.
    pub(crate) fn run_to(&mut self, follower: &mut DeviceFollower, end: u64) {
        while self.block < end {
            self.poll(follower);
            self.render_block();
        }
    }

    pub(crate) fn run(&mut self, follower: &mut DeviceFollower, blocks: u64) {
        self.run_to(follower, self.block + blocks);
    }

    /// Fills the queue with meters that wait for `beat`.
    pub(crate) fn fill_the_queue(&mut self, beat: f64) {
        let meter = || Command::Meter {
            map: MeterMap::default(),
            at: At::Beat(Beat::new(beat)),
        };
        let from = frame(self.block * BLOCK + self.latency);
        while self.machine.command(meter(), from).is_ok() {}
    }

    /// Whether the song still plays far ahead: no stop is queued.
    fn plays_on(&self) -> bool {
        let far = self.block * BLOCK + 10_000_000;
        self.machine
            .transport()
            .plays_in(frame(far)..frame(far + 1))
    }
}

fn controlled(mut config: FollowConfig) -> FollowConfig {
    let device = Recipient::Device(DeviceId::new(5).unwrap());
    config.control = Some(MachineControl::new(device, Group::MIN));
    config
}

fn midnight() -> FollowConfig {
    FollowConfig::time_code(labels(0, 0, 0, 0))
}

/// The bytes of what is due, and marks it sent.
fn sent(follower: &mut DeviceFollower) -> Option<Vec<u8>> {
    let message: Outgoing = follower.outgoing()?;
    follower.mark_sent(&message);
    Some(payload(&message.packets))
}

const PLAY: [u8; 4] = [0x7F, 0x05, 0x06, 0x03];
const STOP: [u8; 4] = [0x7F, 0x05, 0x06, 0x01];

/// A device at 100 bpm: the song starts at frame 2400, with its tempo. It is 0.117 beat in by
/// then, so it is not moved.
#[test]
fn the_song_starts_with_the_device() {
    let mut rig = Rig::new(120.0);
    let mut follower = rig.follow_clock();
    rig.send_start(2, AT_100);
    rig.block = 3;
    let polled = rig.poll(&mut follower);
    assert!(polled.has_changed);
    assert_eq!(follower.status().following, Following::Rolling);
    let position = |n| rig.machine.transport().at(frame(n)).position_at(frame(n));
    assert_eq!(position(2_399).state, PlayState::Stopped);
    let at = position(2_400);
    assert_eq!(at.state, PlayState::Playing);
    assert_eq!(at.tempo.get(), 100.0);
    assert_eq!(at.beat, Beat::ZERO);
}

#[test]
fn a_follow_takes_the_commands_that_wait() {
    let mut rig = Rig::new(120.0);
    let at = At::Frame(frame(48_000));
    rig.give(Command::Seek {
        to: Beat::new(16.0),
        at,
    });
    rig.give(Command::Tempo { map: map(60.0), at });
    let position = rig.position_now();
    let (follower, taken) =
        DeviceFollower::new(FollowConfig::midi_clock(), &mut rig.machine, &position);
    let taken: Vec<_> = taken.iter().map(|waiting| &waiting.command).collect();
    assert!(
        matches!(taken[..], [Command::Seek { .. }, Command::Tempo { .. }]),
        "{taken:?}"
    );
    assert_eq!(follower.app_transport().tempo_map, map(60.0));
    assert_eq!(rig.machine.deadline(), None);
}

#[test]
fn the_end_gives_the_tempo_of_the_app_back() {
    let mut rig = Rig::new(100.0);
    let mut follower = rig.follow_clock();
    rig.send_start(40, AT_150);
    rig.run(&mut follower, 60);
    assert!(rig.is_at_150(), "{}", rig.tempo());
    assert!(!follower.is_finished());
    rig.end(&mut follower);
    assert!(!follower.is_finished(), "the tempo is not applied yet");
    assert_eq!(follower.status().following, Following::Disarmed);
    rig.run(&mut follower, 3);
    assert_eq!(rig.tempo(), 100.0);
    assert!(follower.is_finished());
}

/// The device stops and the follow ends at once: the stop happens.
#[test]
fn a_stop_of_the_device_stays_when_the_follow_ends_at_once() {
    let mut rig = Rig::new(120.0);
    let mut follower = rig.follow_clock();
    rig.send_start(40, AT_100);
    rig.run(&mut follower, 50);
    assert_eq!(rig.state(), PlayState::Playing);
    rig.send_at(rig.now().as_micros(), real_time(RealTime::Stop));
    rig.poll(&mut follower);
    rig.end(&mut follower);
    rig.render(3);
    assert_eq!(rig.state(), PlayState::Stopped);
    assert_eq!(rig.tempo(), 120.0);
}

/// 48 clocks, 20 ms apart, the last at 940 ms. It is lost 100 ms later, and the freewheel of 1 s
/// ends when what is heard is past 2040 ms.
#[test]
fn a_silent_device_stops_the_transport_after_the_freewheel() {
    let mut rig = Rig::new(120.0);
    let mut follower = rig.follow_clock();
    rig.send_start(48, 20_000);
    rig.run_to(&mut follower, 199);
    assert!(matches!(
        follower.status().following,
        Following::Freewheeling { .. }
    ));
    rig.poll(&mut follower);
    assert!(rig.plays_on());
    rig.render(1);
    rig.run_to(&mut follower, 201);
    rig.poll(&mut follower);
    assert!(!rig.plays_on());
    assert_eq!(follower.status().following, Following::Armed);
}

#[test]
fn a_closed_port_is_a_lost_device() {
    let mut rig = Rig::new(120.0);
    let mut follower = rig.follow_clock();
    rig.send_start(48, 20_000);
    rig.run_to(&mut follower, 90);
    assert!(follower.port_closed(rig.now()));
    rig.poll(&mut follower);
    assert!(matches!(
        follower.status().following,
        Following::Freewheeling { .. }
    ));
    assert!(!follower.port_closed(rig.now()));
}

/// Seek 8 at 120 bpm is 4 s, so 01:00:04:00 at 25 frames a second.
#[test]
fn a_time_code_device_is_located_at_the_rate_it_stated() {
    let mut rig = Rig::new(120.0);
    let config = controlled(FollowConfig::time_code(labels(1, 0, 0, 0)));
    let mut follower = rig.follow(config);
    assert_eq!(
        rig.command(&mut follower, seek(8.0)),
        CommandRoute::LeftToDevice
    );
    // No rate is known yet.
    assert_eq!(follower.outgoing(), None);
    for n in 0..16 {
        follower.receive(quarter_frame(n), at_ms(10 * n));
    }
    let message = follower.outgoing().unwrap();
    assert_eq!(message.packets.len(), 2);
    assert_eq!(
        payload(&message.packets),
        [
            0x7F, 0x05, 0x06, 0x44, 0x06, 0x01, 0x21, 0x00, 0x04, 0x00, 0x00
        ]
    );
    assert_eq!(follower.losses().messages.dropped(), 0);
}

/// A clock source has no time code: beat 8 is sixteenth 32.
#[test]
fn a_clock_device_is_located_with_a_song_position_pointer() {
    let mut rig = Rig::new(120.0);
    let mut follower = rig.follow(controlled(FollowConfig::midi_clock()));
    rig.command(&mut follower, seek(8.0));
    let message = follower.outgoing().unwrap();
    assert_eq!(message.packets[..], [pointer(32)]);
    follower.mark_sent(&message);
    // 32.8 sixteenths, to the nearest one.
    rig.command(&mut follower, seek(8.2));
    let message = follower.outgoing().unwrap();
    assert_eq!(message.packets[..], [pointer(33)]);
    follower.mark_sent(&message);
    // Of two locates only the newest is due.
    rig.command(&mut follower, seek(8.0));
    rig.command(&mut follower, seek(16.0));
    let message = follower.outgoing().unwrap();
    assert_eq!(message.packets[..], [pointer(64)]);
    follower.mark_sent(&message);
    assert_eq!(follower.outgoing(), None);
    // Sixteenth 16 384 is one past the last.
    rig.command(&mut follower, seek(4_096.0));
    assert_eq!(follower.outgoing(), None);
    assert_eq!(follower.losses().messages.refused, 1);
}

#[test]
fn a_pointer_is_not_sent_to_a_device_that_plays() {
    let mut rig = Rig::new(120.0);
    let mut follower = rig.follow(controlled(FollowConfig::midi_clock()));
    rig.send_start(40, AT_100);
    rig.run(&mut follower, 10);
    rig.command(&mut follower, seek(8.0));
    assert_eq!(follower.outgoing(), None);
    assert_eq!(follower.losses().messages.refused, 1);
    // After a stop of the app the device is about to stop: the pointer waits for that.
    rig.command(&mut follower, stop());
    rig.command(&mut follower, seek(8.0));
    assert_eq!(sent(&mut follower).unwrap(), STOP);
    assert_eq!(follower.outgoing(), None);
    follower.receive(real_time(RealTime::Stop), rig.now());
    assert_eq!(follower.outgoing().unwrap().packets[..], [pointer(32)]);
    assert_eq!(follower.losses().messages.refused, 1);
}

/// The device plays 1 % fast, so the published map does too. What comes back is the app's own.
#[test]
fn the_map_that_comes_back_is_not_scaled() {
    let mut rig = Rig::new(120.0);
    let mut follower = rig.follow(midnight());
    for n in 0..300 {
        rig.send_at(n * 10_000 * 100 / 101, quarter_frame(n));
    }
    rig.run(&mut follower, 290);
    assert!((rig.tempo() - 121.2).abs() < 0.5, "{}", rig.tempo());
    rig.end(&mut follower);
    rig.run(&mut follower, 3);
    assert_eq!(rig.machine.transport().tempo_map(), &map(120.0));
}

/// While following at 1 % over, the published map runs that fast. The time code asked of the
/// device is from the app's own: beat 8 is 4 s.
#[test]
fn a_locate_is_from_the_map_of_the_app() {
    let mut rig = Rig::new(120.0);
    let mut follower = rig.follow(controlled(midnight()));
    for n in 0..300 {
        rig.send_at(n * 10_000 * 100 / 101, quarter_frame(n));
    }
    rig.run(&mut follower, 290);
    assert!(rig.tempo() > 120.5, "{}", rig.tempo());
    rig.command(&mut follower, seek(8.0));
    assert_eq!(
        sent(&mut follower).unwrap(),
        [
            0x7F, 0x05, 0x06, 0x44, 0x06, 0x01, 0x20, 0x00, 0x04, 0x00, 0x00
        ]
    );
}

/// With time code the map says which beat a time of the device is, so a tempo is queued.
#[test]
fn a_tempo_is_queued_while_time_code_is_followed() {
    let mut rig = Rig::new(120.0);
    let mut follower = rig.follow(midnight());
    assert!(matches!(
        rig.command(&mut follower, tempo(90.0)),
        CommandRoute::Queued(_)
    ));
    assert!(rig.poll(&mut follower).has_changed);
    rig.render(2);
    assert_eq!(rig.tempo(), 90.0);
    assert_eq!(follower.app_transport().tempo_map, map(90.0));
}

#[test]
fn what_is_due_stays_until_it_is_marked_sent() {
    let mut rig = Rig::new(120.0);
    let mut follower = rig.follow(controlled(FollowConfig::midi_clock()));
    rig.command(&mut follower, play());
    let first = follower.outgoing().unwrap();
    assert_eq!(payload(&first.packets), PLAY);
    assert_eq!(follower.outgoing(), Some(first.clone()));
    // The newest motion takes its place, and marking the old one leaves the new one.
    rig.command(&mut follower, stop());
    assert_eq!(payload(&follower.outgoing().unwrap().packets), STOP);
    follower.mark_sent(&first);
    assert_eq!(sent(&mut follower).unwrap(), STOP);
    assert_eq!(follower.outgoing(), None);
    assert_eq!(follower.losses().messages.dropped(), 0);

    rig.command(&mut follower, play());
    follower.port_closed(rig.now());
    assert_eq!(follower.outgoing(), None);
    assert_eq!(follower.losses().messages.refused, 1);

    rig.command(&mut follower, play());
    rig.set_config(&mut follower);
    assert_eq!(follower.outgoing(), None);
    assert_eq!(follower.losses().messages.refused, 2);
}

#[test]
fn a_device_that_starts_by_itself_is_not_told_to_play() {
    let mut rig = Rig::new(120.0);
    let mut follower = rig.follow(controlled(FollowConfig::midi_clock()));
    rig.command(&mut follower, play());
    rig.send_start(2, AT_100);
    rig.run(&mut follower, 5);
    assert_eq!(follower.outgoing(), None);
    assert_eq!(follower.losses().messages.dropped(), 0);
}

#[test]
fn without_a_sound_card_nothing_is_moved_and_commands_still_work() {
    let mut rig = Rig::new(100.0);
    let mut follower = rig.follow_clock();
    rig.has_sound_card = false;
    rig.send_start(40, AT_150);
    rig.run(&mut follower, 60);
    assert!(!rig.has_changed);
    assert_eq!(rig.state(), PlayState::Stopped);
    assert_eq!(rig.tempo(), 100.0);
    assert!(matches!(
        rig.command(&mut follower, stop()),
        CommandRoute::Queued(_)
    ));
    rig.end(&mut follower);
    rig.run(&mut follower, 3);
    assert!(follower.is_finished());
}

/// A call other than a poll that changes the transport is told at the next poll.
#[test]
fn a_change_at_a_command_is_told_at_the_next_poll() {
    let mut rig = Rig::new(120.0);
    rig.give(play());
    rig.render(2);
    let mut follower = rig.follow_clock();
    rig.render(1);
    assert!(!rig.poll(&mut follower).has_changed);
    rig.command(&mut follower, stop());
    assert!(rig.poll(&mut follower).has_changed);
    assert!(!rig.poll(&mut follower).has_changed);
}

/// What each command of the app does while a clock is followed.
#[test]
fn what_the_app_asks_is_queued_or_left_to_the_device() {
    let mut rig = Rig::new(120.0);
    let mut follower = rig.follow(controlled(FollowConfig::midi_clock()));
    let left = CommandRoute::LeftToDevice;
    assert_eq!(rig.command(&mut follower, play()), left);
    assert_eq!(sent(&mut follower).unwrap(), PLAY);

    let loop_of_a_bar = Command::Loop {
        region: region(0.0, 4.0),
        at: At::NextBlock,
    };
    assert_eq!(rig.command(&mut follower, loop_of_a_bar), left);
    assert_eq!(rig.command(&mut follower, tempo(90.0)), left);
    assert_eq!(follower.app_transport().tempo_map, map(90.0));
    assert_eq!(follower.app_transport().loop_region, region(0.0, 4.0));
    assert_eq!(follower.outgoing(), None);
    assert_eq!(rig.machine.deadline(), None);

    let meter = Command::Meter {
        map: MeterMap::default(),
        at: At::NextBlock,
    };
    assert!(matches!(
        rig.command(&mut follower, meter),
        CommandRoute::Queued(_)
    ));
    assert_eq!(follower.status().following, Following::Armed);

    // A stop for a later bar is for the next block.
    let later = Command::Stop {
        at: At::NextBar,
        mode: StopMode::Pause,
    };
    let CommandRoute::Queued(id) = rig.command(&mut follower, later) else {
        panic!("a stop is queued");
    };
    assert_eq!(follower.status().following, Following::Disarmed);
    assert_eq!(sent(&mut follower).unwrap(), STOP);
    rig.render(3);
    assert!(!rig.machine.is_waiting(id));

    assert_eq!(rig.command(&mut follower, play()), left);
    assert_eq!(follower.status().following, Following::Armed);
    assert_eq!(sent(&mut follower).unwrap(), PLAY);
}

/// What could never take effect is refused also where the device would decide it.
#[test]
fn a_wrong_command_is_refused_while_following() {
    let mut rig = Rig::new(120.0);
    let mut follower = rig.follow_clock();
    let position = rig.position_now();
    let wrong = Command::Play {
        at: At::Beat(Beat::new(1.0)),
    };
    assert!(
        follower
            .command(&mut rig.machine, &position, wrong)
            .is_err()
    );
}

#[test]
fn a_stop_that_a_full_queue_refuses_does_not_disarm() {
    let mut rig = Rig::new(120.0);
    let mut follower = rig.follow(controlled(FollowConfig::midi_clock()));
    rig.fill_the_queue(1_000.0);
    let position = rig.position_now();
    assert!(
        follower
            .command(&mut rig.machine, &position, stop())
            .is_err()
    );
    assert_eq!(follower.status().following, Following::Armed);
    assert_eq!(follower.outgoing(), None);
}

/// What the follower cannot queue is counted, and asked for again.
#[test]
fn a_full_queue_is_counted() {
    let mut rig = Rig::new(120.0);
    let mut follower = rig.follow_clock();
    rig.fill_the_queue(1_000.0);
    rig.send_start(40, AT_100);
    rig.run(&mut follower, 20);
    assert!(follower.losses().commands.refused > 0);
    assert_eq!(rig.state(), PlayState::Stopped);
}

#[test]
fn the_next_poll_is_due_within_10_ms_while_following() {
    let mut rig = Rig::new(120.0);
    let mut follower = rig.follow_clock();
    assert_eq!(follower.deadline(at_ms(5)), Some(at_ms(15)));
    // A clock that is lost 100 ms from now does not put the poll off.
    follower.receive(real_time(RealTime::Start), at_ms(0));
    follower.receive(real_time(RealTime::TimingClock), at_ms(0));
    follower.receive(real_time(RealTime::TimingClock), at_ms(20));
    assert_eq!(follower.deadline(at_ms(115)), Some(at_ms(120)));
    rig.end(&mut follower);
    assert_eq!(follower.deadline(at_ms(5)), None);
    assert!(!follower.receive(real_time(RealTime::Stop), at_ms(6)));
}

/// JSON has the names of the fields, and postcard only their values in order, so there a field
/// that is left out makes the rest unreadable.
#[cfg(feature = "serde")]
#[test]
fn a_configuration_is_saved_and_loaded() {
    let time_code = FollowConfig::time_code(labels(1, 2, 3, 4));
    for config in [
        FollowConfig::midi_clock(),
        time_code.clone(),
        controlled(FollowConfig::midi_clock()),
        controlled(time_code),
    ] {
        let json = serde_json::to_string(&config).unwrap();
        assert_eq!(serde_json::from_str::<FollowConfig>(&json).unwrap(), config);
        let bytes = postcard::to_allocvec(&config).unwrap();
        let read = postcard::from_bytes::<FollowConfig>(&bytes);
        assert_eq!(read.as_ref(), Ok(&config), "{bytes:?}");
    }
}

#[cfg(feature = "serde")]
#[test]
fn a_configuration_saved_without_a_control_has_none() {
    let config = FollowConfig::midi_clock();
    let mut json = serde_json::to_value(&config).unwrap();
    json.as_object_mut().unwrap().remove("control").unwrap();
    assert_eq!(
        serde_json::from_value::<FollowConfig>(json).unwrap(),
        config
    );
}
