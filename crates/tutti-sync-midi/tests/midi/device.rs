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
use tutti_sync_midi::tutti_sync::tutti_units::{Beat, Bpm, Frame, SampleRate, Samples, Seconds};
use tutti_sync_midi::tutti_sync::{Following, Freewheel, Heard};
use tutti_sync_midi::tutti_ump::{Group, Instant, Message, Ump};
use tutti_sync_midi::tutti_universal_sysex::mtc::{self, Rate, TimeCode};
use tutti_sync_midi::tutti_universal_sysex::universal::RealTime as UniversalRealTime;
use tutti_sync_midi::tutti_universal_sysex::{DeviceId, Recipient, Universal};
use tutti_sync_midi::{
    CommandRoute, DeviceFollower, FollowConfig, MachineControl, Outgoing, Polled, RenderPosition,
};

use crate::mtc::labels;
use crate::packet::sysex;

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
pub(crate) fn quarter_frame(n: u64) -> Ump {
    let time = TimeCode::from_frame_count(2 * (n / 8), Rate::Fps25);
    let piece = time.quarter_frames().frames()[(n % 8) as usize];
    system(System::Common(Common::QuarterFrame(piece)))
}

/// The bytes of the System Exclusive message in `packets`, without its start and end.
pub(crate) fn payload(packets: &[Ump]) -> Vec<u8> {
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

    /// The device sends no more of what it was to send.
    pub(crate) fn forget_what_is_to_be_sent(&mut self) {
        self.sending.clear();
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

pub(crate) fn controlled(mut config: FollowConfig) -> FollowConfig {
    let device = Recipient::Device(DeviceId::new(5).unwrap());
    config.control = Some(MachineControl::new(device, Group::MIN, Rate::Fps25));
    config
}

fn midnight() -> FollowConfig {
    FollowConfig::time_code(labels(0, 0, 0, 0))
}

/// The bytes of what is due, and marks it sent.
pub(crate) fn sent(follower: &mut DeviceFollower) -> Option<Vec<u8>> {
    let message: Outgoing = follower.outgoing()?;
    follower.mark_sent(&message, at_ms(0));
    Some(payload(&message.packets))
}

pub(crate) const PLAY: [u8; 4] = [0x7F, 0x05, 0x06, 0x03];
pub(crate) const STOP: [u8; 4] = [0x7F, 0x05, 0x06, 0x01];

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

/// What a device `05` that is set to `rate` is located to, from `00:00:00:00`.
fn located(rate: Rate, hour_and_rate: u8, rest: [u8; 4]) -> (DeviceFollower, Rig, Vec<u8>) {
    let mut rig = Rig::new(120.0);
    let mut config = controlled(midnight());
    if let Some(control) = &mut config.control {
        control.rate = rate;
    }
    let follower = rig.follow(config);
    let mut bytes = vec![0x7F, 0x05, 0x06, 0x44, 0x06, 0x01, hour_and_rate];
    bytes.extend(rest);
    (follower, rig, bytes)
}

/// Beat 1200 at 120 bpm is 600 s: 17 982.018 drop frames, which is ten minutes and two
/// hundredths of a frame, and 18 000 frames that drop none.
const DROP: (u8, [u8; 4]) = (0x40, [0x0A, 0x00, 0x00, 0x02]);
const NON_DROP: (u8, [u8; 4]) = (0x60, [0x0A, 0x00, 0x00, 0x00]);

#[test]
fn a_locate_is_at_the_configured_rate_until_the_device_states_one() {
    let (mut follower, mut rig, at_drop) = located(Rate::Fps30DropFrame, DROP.0, DROP.1);
    rig.command(&mut follower, seek(1_200.0));
    assert_eq!(sent(&mut follower).unwrap(), at_drop);
    // A cycle of Quarter Frames states 30 frames that drop none.
    for n in 0..16 {
        let time = TimeCode::from_frame_count(2 * (n / 8), Rate::Fps30);
        let piece = time.quarter_frames().frames()[(n % 8) as usize];
        let message = System::Common(Common::QuarterFrame(piece));
        follower.receive(system(message), at_ms(10 * n));
    }
    rig.command(&mut follower, seek(1_200.0));
    let (_, _, at_non_drop) = located(Rate::Fps30, NON_DROP.0, NON_DROP.1);
    assert_eq!(sent(&mut follower).unwrap(), at_non_drop);
    // The closed port does not forget the rate.
    follower.port_closed(at_ms(200));
    rig.command(&mut follower, seek(1_200.0));
    assert_eq!(sent(&mut follower).unwrap(), at_non_drop);
    // Another configuration is another device.
    let mut config = controlled(midnight());
    if let Some(control) = &mut config.control {
        control.rate = Rate::Fps30DropFrame;
    }
    let position = rig.position_now();
    let _ = follower.set_config(config, &mut rig.machine, &position);
    rig.command(&mut follower, seek(1_200.0));
    assert_eq!(sent(&mut follower).unwrap(), at_drop);
}

/// A device that stands sends no Quarter Frames. A Full Message states its rate.
#[test]
fn a_full_message_states_the_rate() {
    let (mut follower, mut rig, at_non_drop) =
        located(Rate::Fps30DropFrame, NON_DROP.0, NON_DROP.1);
    let time = TimeCode::new(Rate::Fps30, labels(0, 0, 5, 0)).unwrap();
    let message = Universal::RealTime(UniversalRealTime::MidiTimeCode(mtc::Message::FullMessage(
        time,
    )));
    for packet in sysex(Group::MIN, message) {
        follower.receive(packet, at_ms(0));
    }
    rig.command(&mut follower, seek(1_200.0));
    assert_eq!(sent(&mut follower).unwrap(), at_non_drop);
}

/// Seek 4 at 120 bpm is 2 s, so 01:00:02:00 at 25 frames a second. The play waits its turn.
#[test]
fn a_locate_goes_before_the_play_asked_after_it() {
    let mut rig = Rig::new(120.0);
    let config = controlled(FollowConfig::time_code(labels(1, 0, 0, 0)));
    let mut follower = rig.follow(config);
    rig.command(&mut follower, seek(4.0));
    rig.command(&mut follower, play());
    let locate = [
        0x7F, 0x05, 0x06, 0x44, 0x06, 0x01, 0x21, 0x00, 0x02, 0x00, 0x00,
    ];
    let first = follower.outgoing().unwrap();
    assert_eq!(payload(&first.packets), locate);
    assert_eq!(first.packets.len(), 2);
    // It is refused, and nothing overtakes it.
    assert_eq!(follower.outgoing(), Some(first.clone()));
    follower.mark_sent(&first, at_ms(0));
    assert_eq!(sent(&mut follower).unwrap(), PLAY);
    assert_eq!(follower.outgoing(), None);
}

/// A locate leaves a time code device paused, so it is told to play again.
#[test]
fn a_seek_of_a_time_code_device_that_plays_is_a_locate_and_a_play() {
    let mut rig = Rig::new(120.0);
    let mut follower = rig.follow(controlled(midnight()));
    for n in 0..300 {
        rig.send_at(n * 10_000, quarter_frame(n));
    }
    rig.run(&mut follower, 100);
    rig.command(&mut follower, seek(8.0));
    assert_eq!(sent(&mut follower).unwrap()[3], 0x44);
    assert_eq!(sent(&mut follower).unwrap(), PLAY);
    assert_eq!(follower.outgoing(), None);
    // After a stop of the app it is left standing.
    rig.command(&mut follower, stop());
    rig.command(&mut follower, seek(8.0));
    assert_eq!(sent(&mut follower).unwrap(), STOP);
    assert_eq!(sent(&mut follower).unwrap()[3], 0x44);
    assert_eq!(follower.outgoing(), None);
}

#[test]
fn a_stop_seek_and_play_none_sent_end_in_what_was_asked_last() {
    for (config, expected) in [(FollowConfig::midi_clock(), 3), (midnight(), 2)] {
        let is_clock = expected == 3;
        let mut rig = Rig::new(120.0);
        let mut follower = rig.follow(controlled(config));
        rig.command(&mut follower, stop());
        rig.command(&mut follower, seek(4.0));
        rig.command(&mut follower, play());
        // A pointer needs the device stopped; a locate stops it by itself.
        if is_clock {
            assert_eq!(sent(&mut follower).unwrap(), STOP);
            let message = follower.outgoing().unwrap();
            assert_eq!(message.packets[..], [pointer(16)]);
            follower.mark_sent(&message, at_ms(0));
        } else {
            assert_eq!(sent(&mut follower).unwrap()[3], 0x44);
        }
        assert_eq!(sent(&mut follower).unwrap(), PLAY);
        assert_eq!(follower.outgoing(), None);
    }
}

/// The device starts while the locate is still due: it is paused by the locate, so the play
/// behind it stays.
#[test]
fn a_start_of_the_device_keeps_a_play_behind_a_locate() {
    let mut rig = Rig::new(120.0);
    let mut follower = rig.follow(controlled(midnight()));
    rig.command(&mut follower, seek(8.0));
    rig.command(&mut follower, play());
    for n in 0..16 {
        follower.receive(quarter_frame(n), at_ms(10 * n));
    }
    assert_eq!(sent(&mut follower).unwrap()[3], 0x44);
    assert_eq!(sent(&mut follower).unwrap(), PLAY);
}

/// What the app asked of the device holds until the device does something of its own.
#[test]
fn a_seek_leaves_the_device_as_it_has_put_itself() {
    let mut rig = Rig::new(120.0);
    let mut follower = rig.follow(controlled(FollowConfig::midi_clock()));
    rig.command(&mut follower, stop());
    assert_eq!(sent(&mut follower).unwrap(), STOP);
    // Its own panel.
    rig.send_start(2, AT_100);
    rig.run(&mut follower, 5);
    rig.command(&mut follower, seek(8.0));
    assert_eq!(sent(&mut follower).unwrap(), STOP);
    follower.receive(real_time(RealTime::Stop), rig.now());
    let message = follower.outgoing().unwrap();
    assert_eq!(message.packets[..], [pointer(32)]);
    follower.mark_sent(&message, at_ms(0));
    assert_eq!(sent(&mut follower).unwrap(), PLAY);

    // It plays, and is stopped at its own panel: the seek leaves it standing.
    rig.command(&mut follower, play());
    assert_eq!(sent(&mut follower).unwrap(), PLAY);
    rig.send_clocks(2, AT_100);
    follower.receive(real_time(RealTime::Continue), rig.now());
    follower.receive(real_time(RealTime::TimingClock), rig.now());
    follower.receive(real_time(RealTime::Stop), rig.now());
    rig.command(&mut follower, seek(4.0));
    let message = follower.outgoing().unwrap();
    assert_eq!(message.packets[..], [pointer(16)]);
    follower.mark_sent(&message, at_ms(0));
    assert_eq!(follower.outgoing(), None);
}

/// A play that was never sent does not start the device at a later seek.
#[test]
fn what_is_cleared_is_counted_and_forgotten() {
    let mut rig = Rig::new(120.0);
    let mut follower = rig.follow(controlled(FollowConfig::midi_clock()));
    rig.command(&mut follower, seek(8.0));
    rig.command(&mut follower, play());
    follower.clear_outgoing();
    assert_eq!(follower.outgoing(), None);
    // The pointer and the play: the device stands, so no stop goes before them.
    assert_eq!(follower.losses().messages.refused, 2);
    rig.command(&mut follower, seek(4.0));
    let message = follower.outgoing().unwrap();
    assert_eq!(message.packets[..], [pointer(16)]);
    follower.mark_sent(&message, at_ms(0));
    assert_eq!(follower.outgoing(), None);
}

/// What is due can still be sent after the end, so the device is still heard.
#[test]
fn a_pointer_that_waits_at_the_end_is_sent_once_the_device_stops() {
    let mut rig = Rig::new(120.0);
    let mut follower = rig.follow(controlled(FollowConfig::midi_clock()));
    rig.send_start(40, AT_100);
    rig.run(&mut follower, 10);
    rig.command(&mut follower, stop());
    rig.command(&mut follower, seek(8.0));
    rig.end(&mut follower);
    assert_eq!(sent(&mut follower).unwrap(), STOP);
    assert_eq!(follower.outgoing(), None);
    assert!(!follower.receive(real_time(RealTime::Stop), rig.now()));
    assert_eq!(follower.outgoing().unwrap().packets[..], [pointer(32)]);
    follower.clear_outgoing();
    assert_eq!(follower.losses().messages.refused, 1);
}

/// A clock source has no time code: beat 8 is sixteenth 32.
#[test]
fn a_clock_device_is_located_with_a_song_position_pointer() {
    let mut rig = Rig::new(120.0);
    let mut follower = rig.follow(controlled(FollowConfig::midi_clock()));
    rig.command(&mut follower, seek(8.0));
    let message = follower.outgoing().unwrap();
    assert_eq!(message.packets[..], [pointer(32)]);
    follower.mark_sent(&message, at_ms(0));
    // 32.8 sixteenths, to the nearest one.
    rig.command(&mut follower, seek(8.2));
    let message = follower.outgoing().unwrap();
    assert_eq!(message.packets[..], [pointer(33)]);
    follower.mark_sent(&message, at_ms(0));
    // Of two locates only the newest is due.
    rig.command(&mut follower, seek(8.0));
    rig.command(&mut follower, seek(16.0));
    let message = follower.outgoing().unwrap();
    assert_eq!(message.packets[..], [pointer(64)]);
    follower.mark_sent(&message, at_ms(0));
    assert_eq!(follower.outgoing(), None);
    // Sixteenth 16 384 is one past the last.
    rig.command(&mut follower, seek(4_096.0));
    assert_eq!(follower.outgoing(), None);
    assert_eq!(follower.losses().messages.refused, 1);
}

#[test]
fn a_seek_of_a_clock_device_that_plays_stops_it_first() {
    let mut rig = Rig::new(120.0);
    let mut follower = rig.follow(controlled(FollowConfig::midi_clock()));
    rig.send_start(40, AT_100);
    rig.run(&mut follower, 10);
    rig.command(&mut follower, seek(8.0));
    assert_eq!(sent(&mut follower).unwrap(), STOP);
    // The pointer waits until the device has stopped, and the play behind it.
    assert_eq!(follower.outgoing(), None);
    follower.receive(real_time(RealTime::Stop), rig.now());
    let message = follower.outgoing().unwrap();
    assert_eq!(message.packets[..], [pointer(32)]);
    follower.mark_sent(&message, at_ms(0));
    assert_eq!(sent(&mut follower).unwrap(), PLAY);
    assert_eq!(follower.losses().messages.dropped(), 0);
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
    follower.mark_sent(&first, at_ms(0));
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

/// A stop that was lost on the way is sent again with the pointer, which needs the device stopped.
#[test]
fn a_seek_sends_a_stop_again_to_a_device_that_plays_on() {
    let mut rig = Rig::new(120.0);
    let mut follower = rig.follow(controlled(FollowConfig::midi_clock()));
    rig.send_start(40, AT_100);
    rig.run(&mut follower, 10);
    rig.command(&mut follower, stop());
    assert_eq!(sent(&mut follower).unwrap(), STOP);
    rig.command(&mut follower, seek(8.0));
    assert_eq!(sent(&mut follower).unwrap(), STOP);
    assert_eq!(follower.outgoing(), None);
}

/// A stop that is still due says more than what the device has done since it was asked.
#[test]
fn a_stop_that_is_due_holds_through_a_start_of_the_device() {
    let mut rig = Rig::new(120.0);
    let mut follower = rig.follow(controlled(midnight()));
    rig.command(&mut follower, stop());
    for n in 0..16 {
        follower.receive(quarter_frame(n), at_ms(10 * n));
    }
    rig.command(&mut follower, seek(8.0));
    assert_eq!(sent(&mut follower).unwrap(), STOP);
    assert_eq!(sent(&mut follower).unwrap()[3], 0x44);
    assert_eq!(follower.outgoing(), None);
}

/// A time code device that stands falls silent, so it is heard at a poll.
fn playing_time_code(rig: &mut Rig) -> DeviceFollower {
    let mut follower = rig.follow(controlled(midnight()));
    for n in 0..40 {
        rig.send_at(n * 10_000, quarter_frame(n));
    }
    rig.run(&mut follower, 40);
    follower
}

/// The device is silent while it locates. That is not a stop of its own.
#[test]
fn a_seek_while_the_device_locates_still_plays() {
    let mut rig = Rig::new(120.0);
    let mut follower = playing_time_code(&mut rig);
    rig.command(&mut follower, play());
    assert_eq!(sent(&mut follower).unwrap(), PLAY);
    rig.command(&mut follower, seek(8.0));
    assert_eq!(sent(&mut follower).unwrap()[3], 0x44);
    assert_eq!(sent(&mut follower).unwrap(), PLAY);
    rig.run_to(&mut follower, 100);
    rig.command(&mut follower, seek(4.0));
    assert_eq!(sent(&mut follower).unwrap()[3], 0x44);
    assert_eq!(sent(&mut follower).unwrap(), PLAY);
}

/// The device is stopped at its own panel after the app's play: a seek leaves it standing.
#[test]
fn a_seek_leaves_a_device_that_has_stopped_by_itself_standing() {
    let mut rig = Rig::new(120.0);
    let mut follower = playing_time_code(&mut rig);
    rig.command(&mut follower, play());
    assert_eq!(sent(&mut follower).unwrap(), PLAY);
    rig.run_to(&mut follower, 100);
    rig.command(&mut follower, seek(4.0));
    assert_eq!(sent(&mut follower).unwrap()[3], 0x44);
    assert_eq!(follower.outgoing(), None);
}

/// A clock device that was followed for 90 ms: its last clock came at 75 ms.
fn about_to_seek(rig: &mut Rig) -> DeviceFollower {
    let mut follower = rig.follow(controlled(FollowConfig::midi_clock()));
    rig.send_start(200, AT_100);
    rig.run(&mut follower, 10);
    follower
}

fn micros(micros: u64) -> Instant {
    Instant::from_micros(micros)
}

/// Sends the next message for `at`, and returns whether a poll is due.
fn send_at(follower: &mut DeviceFollower, at: Instant) -> bool {
    let message = follower.outgoing().unwrap();
    follower.mark_sent(&message, at)
}

/// The device plays, and is sent to beat 32. It stops, takes the pointer and continues.
#[test]
fn the_transport_plays_from_where_the_pointer_sent_the_device() {
    let mut rig = Rig::new(120.0);
    let mut follower = about_to_seek(&mut rig);
    rig.command(&mut follower, seek(32.0));
    assert!(!send_at(&mut follower, rig.now()));
    assert!(follower.receive(real_time(RealTime::Stop), rig.now()));
    let pointed = follower.outgoing().unwrap();
    assert_eq!(pointed.packets[..], [pointer(128)]);
    // The follower has a poll due for it.
    assert!(follower.mark_sent(&pointed, rig.now()));
    assert_eq!(sent(&mut follower).unwrap(), PLAY);
    follower.receive(real_time(RealTime::Continue), rig.now());
    follower.receive(real_time(RealTime::TimingClock), rig.now());
    rig.forget_what_is_to_be_sent();
    rig.send_clocks(10, AT_100);
    rig.run(&mut follower, 5);
    assert_eq!(rig.state(), PlayState::Playing);
    // 50 ms at 100 bpm are a twelfth of a beat.
    assert!((32.0..32.25).contains(&rig.beat()), "{}", rig.beat());
}

/// The device answers no Machine Control. The pointer and the play are given up 1 s after the stop
/// was sent.
#[test]
fn a_pointer_is_given_up_when_the_device_plays_on() {
    for is_ended in [false, true] {
        let mut rig = Rig::new(120.0);
        let mut follower = about_to_seek(&mut rig);
        rig.command(&mut follower, seek(8.0));
        send_at(&mut follower, micros(100_000));
        if is_ended {
            rig.end(&mut follower);
        }
        rig.run_to(&mut follower, 110);
        assert_eq!(follower.outgoing(), None);
        assert_eq!(
            follower.deadline(micros(1_095_000)),
            Some(micros(1_100_000))
        );
        let position = rig.position_now();
        follower.poll(&mut rig.machine, &position, micros(1_099_999));
        assert!(follower.has_outgoing(), "{is_ended}");
        assert_eq!(follower.losses().messages.refused, 0);
        follower.poll(&mut rig.machine, &position, micros(1_100_000));
        assert!(!follower.has_outgoing(), "{is_ended}");
        assert_eq!(follower.losses().messages.refused, 2);
    }
}

/// No packet comes after the end: the silence lets the pointer out, 100 ms after the last clock.
#[test]
fn a_pointer_goes_to_a_device_that_has_fallen_silent() {
    let mut rig = Rig::new(120.0);
    let mut follower = about_to_seek(&mut rig);
    rig.command(&mut follower, seek(8.0));
    send_at(&mut follower, micros(100_000));
    rig.end(&mut follower);
    assert_eq!(follower.deadline(micros(100_000)), Some(micros(175_000)));
    let position = rig.position_now();
    follower.poll(&mut rig.machine, &position, micros(174_999));
    assert_eq!(follower.outgoing(), None);
    follower.poll(&mut rig.machine, &position, micros(175_000));
    assert_eq!(follower.outgoing().unwrap().packets[..], [pointer(32)]);
    assert_eq!(follower.deadline(micros(175_000)), None);
}

/// A pointer that waited for no stop of ours waits 1 s from the device's start.
#[test]
fn a_pointer_waits_1_s_for_a_device_that_has_started_by_itself() {
    let mut rig = Rig::new(120.0);
    let mut follower = rig.follow(controlled(FollowConfig::midi_clock()));
    rig.command(&mut follower, seek(8.0));
    follower.receive(real_time(RealTime::Start), micros(500_000));
    follower.receive(real_time(RealTime::TimingClock), micros(500_000));
    let position = rig.position_now();
    for tick in 1..50 {
        follower.receive(
            real_time(RealTime::TimingClock),
            micros(500_000 + tick * 20_000),
        );
    }
    follower.poll(&mut rig.machine, &position, micros(1_499_999));
    assert!(follower.has_outgoing());
    follower.poll(&mut rig.machine, &position, micros(1_500_000));
    assert!(!follower.has_outgoing());
    assert_eq!(follower.losses().messages.refused, 1);
}

#[test]
fn what_is_taken_is_neither_lost_nor_sent() {
    let mut rig = Rig::new(120.0);
    let mut follower = about_to_seek(&mut rig);
    rig.command(&mut follower, stop());
    rig.command(&mut follower, seek(8.0));
    rig.command(&mut follower, play());
    let rest = follower.take_outgoing();
    let [first, second, third] = &rest[..] else {
        panic!("{rest:?}");
    };
    assert_eq!(payload(&first.packets), STOP);
    assert_eq!(second.packets[..], [pointer(32)]);
    assert_eq!(payload(&third.packets), PLAY);
    assert!(!follower.has_outgoing());
    assert!(!follower.mark_sent(second, rig.now()));
    rig.set_config(&mut follower);
    assert_eq!(follower.losses().messages.dropped(), 0);
}

/// A play that was taken out is not asked of the next device.
#[test]
fn what_is_taken_is_forgotten() {
    let mut rig = Rig::new(120.0);
    let mut follower = rig.follow(controlled(FollowConfig::midi_clock()));
    rig.command(&mut follower, play());
    assert_eq!(follower.take_outgoing().len(), 1);
    rig.command(&mut follower, seek(8.0));
    assert_eq!(follower.outgoing().unwrap().packets[..], [pointer(32)]);
    send_at(&mut follower, rig.now());
    assert_eq!(follower.outgoing(), None);
}

#[test]
fn an_ended_follower_is_not_finished_while_a_message_is_due() {
    let mut rig = Rig::new(100.0);
    let mut follower = rig.follow(controlled(FollowConfig::midi_clock()));
    rig.send_start(100, AT_150);
    rig.run(&mut follower, 60);
    rig.command(&mut follower, seek(8.0));
    send_at(&mut follower, rig.now());
    rig.end(&mut follower);
    // Nothing renders, so the tempo of the app is not back.
    assert_eq!(follower.outgoing(), None);
    assert!(follower.has_outgoing());
    follower.receive(real_time(RealTime::Stop), rig.now());
    send_at(&mut follower, rig.now());
    assert_eq!(sent(&mut follower).unwrap(), PLAY);
    assert!(!follower.has_outgoing());
    assert!(!follower.is_finished());
    rig.forget_what_is_to_be_sent();
    rig.run(&mut follower, 3);
    assert!(follower.is_finished());

    // And the other way: given back, with a message due.
    let mut rig = Rig::new(100.0);
    let mut follower = rig.follow(controlled(FollowConfig::midi_clock()));
    rig.command(&mut follower, play());
    rig.end(&mut follower);
    rig.run(&mut follower, 3);
    assert!(!follower.is_finished());
    follower.clear_outgoing();
    assert!(follower.is_finished());
}

/// The device's clocks come on group 3, and the pointer goes on group 5. It chooses no group: sent
/// before the device has spoken, it holds for whichever does.
#[test]
fn a_pointer_on_another_group_tells_the_followed_one() {
    let on_three = |message| Ump::from(Message::System(Group::new(3).unwrap(), message));
    for has_spoken in [false, true] {
        let mut rig = Rig::new(120.0);
        let mut config = controlled(FollowConfig::midi_clock());
        if let Some(control) = &mut config.control {
            control.group = Group::new(5).unwrap();
        }
        let mut follower = rig.follow(config);
        if has_spoken {
            let start = on_three(System::RealTime(RealTime::Stop));
            follower.receive(start, rig.now());
            let clock = on_three(System::RealTime(RealTime::TimingClock));
            follower.receive(clock, rig.now());
        }
        rig.command(&mut follower, seek(32.0));
        assert!(send_at(&mut follower, rig.now()));
        for message in [RealTime::Continue, RealTime::TimingClock] {
            follower.receive(on_three(System::RealTime(message)), rig.now());
        }
        for n in 1..8 {
            let clock = on_three(System::RealTime(RealTime::TimingClock));
            rig.send_at(n * AT_100, clock);
        }
        rig.run(&mut follower, 10);
        assert_eq!(rig.state(), PlayState::Playing);
        assert!(
            (32.0..32.25).contains(&rig.beat()),
            "{has_spoken} {}",
            rig.beat()
        );
    }
}

/// Stopped by the app, the engine heeds no move of the device. The transport goes where the app
/// sent it.
#[test]
fn a_seek_after_a_stop_of_the_app_moves_the_transport() {
    // A pointer states sixteenth 128 for beat 32.0625, and time code states the beat itself.
    for (config, stands) in [(FollowConfig::midi_clock(), 32.0), (midnight(), 32.0625)] {
        let mut rig = Rig::new(120.0);
        let mut follower = rig.follow(controlled(config));
        rig.command(&mut follower, stop());
        rig.command(&mut follower, seek(32.0625));
        send_at(&mut follower, rig.now());
        assert!(send_at(&mut follower, rig.now()));
        rig.run(&mut follower, 5);
        assert_eq!(rig.beat(), stands);
        assert_eq!(rig.state(), PlayState::Stopped);
        // A play before the poll leaves the place to the device.
        rig.command(&mut follower, seek(16.0));
        send_at(&mut follower, rig.now());
        rig.command(&mut follower, play());
        rig.run(&mut follower, 5);
        assert_eq!(rig.beat(), stands);
    }
}

/// The device is silent and the transport goes on without it when the app seeks.
#[test]
fn a_seek_of_a_silent_device_moves_the_transport() {
    let mut rig = Rig::new(120.0);
    let mut follower = rig.follow(controlled(FollowConfig::midi_clock()));
    rig.send_start(8, AT_100);
    rig.run(&mut follower, 40);
    assert!(matches!(
        follower.status().following,
        Following::Freewheeling { .. }
    ));
    rig.command(&mut follower, seek(32.0));
    send_at(&mut follower, rig.now());
    rig.run(&mut follower, 5);
    assert_eq!(rig.beat(), 32.0);
    assert_eq!(rig.state(), PlayState::Stopped);
    // It comes back and continues: from beat 32, not from where it fell silent.
    follower.receive(real_time(RealTime::Continue), rig.now());
    follower.receive(real_time(RealTime::TimingClock), rig.now());
    rig.send_clocks(10, AT_100);
    rig.run(&mut follower, 5);
    assert_eq!(rig.state(), PlayState::Playing);
    assert!((32.0..32.25).contains(&rig.beat()), "{}", rig.beat());
}

/// A time code device obeys a locate when it gets to it. Until it is heard to move or to stop, the
/// transport stays with it.
#[test]
fn the_transport_stays_with_a_time_code_device_that_plays_on_after_a_locate() {
    let mut rig = Rig::new(120.0);
    let mut follower = rig.follow(controlled(midnight()));
    for n in 0..200 {
        rig.send_at(n * 10_000, quarter_frame(n));
    }
    rig.run(&mut follower, 100);
    rig.command(&mut follower, seek(32.0));
    send_at(&mut follower, rig.now());
    while rig.block < 200 {
        rig.poll(&mut follower);
        rig.render_block();
        // At 120 bpm it is at beat 2 per second, which is a block's number over 50.
        let device = rig.block as f64 / 50.0;
        assert!(
            (rig.beat() - device).abs() < 0.25,
            "block {}: {} {device}",
            rig.block,
            rig.beat()
        );
        assert_eq!(rig.state(), PlayState::Playing);
    }
    // It falls silent without having stated its new place: the transport goes back to where it
    // last stated to be, 1.99 s in, which is beat 3.98.
    rig.run(&mut follower, 200);
    assert_eq!(rig.state(), PlayState::Stopped);
    assert!((3.75..4.25).contains(&rig.beat()), "{}", rig.beat());
}

/// A time code device is silent when the app seeks, and the transport rolls on without it. With a
/// freewheel that ends, it goes back where the device last stated to be anyway, so it is not moved
/// before. With one that does not, the seek is the one way to get there.
#[test]
fn a_seek_moves_a_freewheeling_transport_only_if_it_rolls_on_for_good() {
    for (freewheel, moves) in [
        (Freewheel::For(Seconds::new(1.0)), false),
        (Freewheel::Unlimited, true),
    ] {
        let mut rig = Rig::new(120.0);
        let mut config = controlled(midnight());
        config.settings.freewheel = freewheel;
        let mut follower = rig.follow(config);
        for n in 0..100 {
            rig.send_at(n * 10_000, quarter_frame(n));
        }
        rig.run(&mut follower, 130);
        assert!(matches!(
            follower.status().following,
            Following::Freewheeling { .. }
        ));
        rig.command(&mut follower, seek(32.0));
        send_at(&mut follower, rig.now());
        rig.run(&mut follower, 10);
        assert_eq!(rig.state(), PlayState::Playing);
        // 140 blocks are beat 2.8, and 10 blocks after beat 32 are beat 32.2.
        let stands = if moves { 32.2 } else { 2.8 };
        assert!((rig.beat() - stands).abs() < 0.25, "{moves} {}", rig.beat());
    }
}

/// The device answers the pointer with a Start, which is from the beginning.
#[test]
fn a_start_after_the_pointer_and_before_the_poll_plays_from_the_beginning() {
    let mut rig = Rig::new(120.0);
    let mut follower = rig.follow(controlled(FollowConfig::midi_clock()));
    rig.command(&mut follower, seek(32.0));
    assert!(send_at(&mut follower, rig.now()));
    rig.send_start(10, AT_100);
    follower.receive(real_time(RealTime::Start), rig.now());
    follower.receive(real_time(RealTime::TimingClock), rig.now());
    rig.run(&mut follower, 5);
    assert_eq!(rig.state(), PlayState::Playing);
    assert!(rig.beat() < 0.25, "{}", rig.beat());
}

/// A new configuration is for another device: where the old one was sent does not move the
/// transport, also if the app stops before the first poll.
#[test]
fn a_new_configuration_forgets_where_the_old_device_was_sent() {
    let mut rig = Rig::new(120.0);
    let mut follower = rig.follow(controlled(FollowConfig::midi_clock()));
    rig.command(&mut follower, seek(32.0));
    send_at(&mut follower, rig.now());
    rig.set_config(&mut follower);
    rig.command(&mut follower, stop());
    rig.run(&mut follower, 5);
    assert_eq!(rig.beat(), 0.0);
}

/// Has the app give `command`, and sends all that can be at `at`.
fn give_and_send(rig: &mut Rig, follower: &mut DeviceFollower, command: Command, at: Instant) {
    rig.command(follower, command);
    while follower.outgoing().is_some() {
        send_at(follower, at);
    }
}

fn starts(follower: &mut DeviceFollower, at: Instant) {
    follower.receive(real_time(RealTime::Continue), at);
    follower.receive(real_time(RealTime::TimingClock), at);
}

/// The answer to the Play is on its way as the Stop is sent. The device stops after it, and a
/// seek in between does not start it again.
#[test]
fn an_answer_to_an_earlier_play_does_not_forget_the_stop() {
    let mut rig = Rig::new(120.0);
    let mut follower = rig.follow(controlled(FollowConfig::midi_clock()));
    give_and_send(&mut rig, &mut follower, play(), at_ms(0));
    give_and_send(&mut rig, &mut follower, stop(), at_ms(0));
    starts(&mut follower, at_ms(10));
    rig.command(&mut follower, seek(8.0));
    assert_eq!(sent(&mut follower).unwrap(), STOP);
    follower.receive(real_time(RealTime::Stop), at_ms(20));
    let message = follower.outgoing().unwrap();
    assert_eq!(message.packets[..], [pointer(32)]);
    follower.mark_sent(&message, at_ms(20));
    assert_eq!(follower.outgoing(), None);
}

/// The answer to an earlier Play, with a Stop sent after it, leaves a later Play due: the device
/// has yet to take the Stop.
#[test]
fn an_answer_to_an_earlier_play_keeps_the_play_asked_after_a_stop() {
    let mut rig = Rig::new(120.0);
    let mut follower = rig.follow(controlled(FollowConfig::midi_clock()));
    give_and_send(&mut rig, &mut follower, play(), at_ms(0));
    give_and_send(&mut rig, &mut follower, stop(), at_ms(0));
    rig.command(&mut follower, play());
    starts(&mut follower, at_ms(10));
    assert_eq!(sent(&mut follower), Some(PLAY.to_vec()));
}

/// A device that answers Play and Stop at once says nothing, and so does one that ignores the
/// Play. A start heard within 1 s of the Play is taken as its answer, a press on the device's
/// panel included. From 1 s on it is the panel's: the device plays, and a seek leaves it playing.
#[test]
fn a_start_answers_a_play_for_1_s() {
    for (micros_after, plays_after_the_seek) in [(999_999, false), (1_000_000, true)] {
        let mut rig = Rig::new(120.0);
        let mut follower = rig.follow(controlled(FollowConfig::midi_clock()));
        give_and_send(&mut rig, &mut follower, play(), at_ms(0));
        give_and_send(&mut rig, &mut follower, stop(), at_ms(100));
        starts(&mut follower, micros(micros_after));
        rig.command(&mut follower, seek(8.0));
        assert_eq!(sent(&mut follower).unwrap(), STOP);
        follower.receive(real_time(RealTime::Stop), micros(micros_after + 10_000));
        assert_eq!(follower.outgoing().unwrap().packets[..], [pointer(32)]);
        send_at(&mut follower, micros(micros_after + 10_000));
        let play = plays_after_the_seek.then(|| PLAY.to_vec());
        assert_eq!(sent(&mut follower), play, "{micros_after}");
    }
}

/// Dropping what is due, and taking it out, leave the Play that was sent to be answered: its
/// answer does not forget the Stop sent after them.
#[test]
fn what_was_sent_is_still_answered_after_what_is_due_is_gone() {
    for is_taken in [false, true] {
        let mut rig = Rig::new(120.0);
        let mut follower = rig.follow(controlled(FollowConfig::midi_clock()));
        give_and_send(&mut rig, &mut follower, play(), at_ms(0));
        rig.command(&mut follower, seek(8.0));
        if is_taken {
            assert!(!follower.take_outgoing().is_empty());
        } else {
            follower.clear_outgoing();
        }
        give_and_send(&mut rig, &mut follower, stop(), at_ms(0));
        starts(&mut follower, at_ms(10));
        rig.command(&mut follower, seek(4.0));
        assert_eq!(sent(&mut follower).unwrap(), STOP);
        follower.receive(real_time(RealTime::Stop), at_ms(20));
        send_at(&mut follower, at_ms(20));
        assert_eq!(follower.outgoing(), None, "{is_taken}");
    }
}

/// What was sent to the old device is not answered by the new one: a start of the new one is its
/// own.
#[test]
fn a_new_configuration_forgets_what_was_sent_to_the_old_device() {
    let mut rig = Rig::new(120.0);
    let mut follower = rig.follow(controlled(FollowConfig::midi_clock()));
    give_and_send(&mut rig, &mut follower, play(), at_ms(0));
    let position = rig.position_now();
    let config = controlled(FollowConfig::midi_clock());
    let _ = follower.set_config(config, &mut rig.machine, &position);
    give_and_send(&mut rig, &mut follower, stop(), at_ms(0));
    starts(&mut follower, at_ms(10));
    rig.command(&mut follower, seek(8.0));
    assert_eq!(sent(&mut follower).unwrap(), STOP);
    follower.receive(real_time(RealTime::Stop), at_ms(20));
    send_at(&mut follower, at_ms(20));
    assert_eq!(sent(&mut follower).unwrap(), PLAY);
}
