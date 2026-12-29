//! Every sequence of up to four asks of a `DeviceFollower`, against a device that obeys.
//!
//! The device does what RP-013 says of STOP, DEFERRED PLAY and LOCATE, which leaves it paused,
//! and what MIDI 1.0 says of a Song Position Pointer, which a device that plays ignores. It states
//! what it does in MIDI Clock or time code. Its locate takes no time. A clock device may say back
//! the pointer it was sent, or not. After each ask the app sends nothing, one message, or all, and
//! hears of the device or not, or hears of a change only after it has sent more. At the end it
//! sends all, and the transport must play if the device
//! does, at its place. Stopped, that of a clock device stands where the device does. That of a time
//! code device stands where the device last stated to be, as a silent device states no new place, or
//! where the app last sought. After a stop of the app it may also stand where that stop found it, or
//! where the device had last stated to be by then, as the end of a freewheel goes back there.

use tutti_sync_midi::tutti_midi1::system::{Common, Message as System, RealTime};
use tutti_sync_midi::tutti_sync::tutti_timeline::PlayState;
use tutti_sync_midi::tutti_ump::{Instant, Message, Ump};
use tutti_sync_midi::{DeviceFollower, FollowConfig};

use crate::device::{Rig, controlled, payload, play, quarter_frame, real_time, seek, stop};
use crate::mtc::labels;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Ask {
    Play,
    Stop,
    Seek,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Then {
    /// Nothing is sent.
    Wait,
    /// One message is sent, and the app hears what the device does.
    SendOne,
    /// Every message that can be is sent, and the app hears of each.
    SendAll,
    /// Every message that can be is sent before the app hears anything.
    SendUnheard,
    /// Nothing is sent, and the app hears the oldest change that is on its way to it.
    HearOne,
    /// Every message that can be is sent, and then the app hears the oldest change.
    SendHearOne,
}

struct Device {
    is_clock: bool,
    plays: bool,
    /// The beat it is at.
    beat: f64,
    /// What the app last heard it do.
    heard_to_play: bool,
    /// Whether the app hears each start and stop in turn, and not only what the device does by
    /// then. One that has not arrived is on its way.
    in_turn: bool,
    on_its_way: std::collections::VecDeque<bool>,
    /// Whether it says back a pointer it takes, and one it has yet to say.
    echoes: bool,
    echo: Option<Ump>,
    micros: u64,
    /// The next quarter frame it states: at 120 bpm and 25 frames a second, 50 to a beat.
    quarter_frames: u64,
    /// The one after the last it has stated.
    stated: u64,
}

impl Device {
    fn obey(&mut self, packets: &[Ump]) {
        if let [packet] = packets
            && let Ok(Message::System(_, System::Common(Common::SongPositionPointer(sixteenth)))) =
                Message::try_from(*packet)
        {
            if !self.plays {
                self.beat = f64::from(sixteenth.get()) / 4.0;
                self.echo = self.echoes.then_some(*packet);
            }
            return;
        }
        let bytes = payload(packets);
        let played = self.plays;
        match bytes[3] {
            0x01 => self.plays = false,
            0x03 => self.plays = true,
            0x44 => {
                let [minutes, seconds, frames, hundredths] =
                    [7, 8, 9, 10].map(|at| f64::from(bytes[at]));
                let time = minutes * 60.0 + seconds + (frames + hundredths / 100.0) / 25.0;
                // At 120 bpm.
                self.beat = time * 2.0;
                self.quarter_frames = (time * 100.0).round() as u64;
                self.plays = false;
            }
            other => panic!("command {other}"),
        }
        if self.plays != played {
            self.on_its_way.push_back(self.plays);
        }
    }

    /// Tells the follower what the device says and does now, if that is new, and lets a block of
    /// the app go by.
    fn say(&mut self, follower: &mut DeviceFollower, rig: &mut Rig) {
        if self.in_turn {
            while !self.on_its_way.is_empty() {
                self.say_oldest(follower, rig);
            }
        } else {
            self.on_its_way.clear();
        }
        self.say_that(self.plays, follower, rig);
    }

    /// Tells the follower of the oldest start or stop that is on its way, if one is.
    fn say_oldest(&mut self, follower: &mut DeviceFollower, rig: &mut Rig) {
        if let Some(plays) = self.on_its_way.pop_front() {
            self.say_that(plays, follower, rig);
        }
    }

    fn say_that(&mut self, plays: bool, follower: &mut DeviceFollower, rig: &mut Rig) {
        let echo = self.echo.take();
        if echo.is_none() && plays == self.heard_to_play {
            return;
        }
        let at = |micros| Instant::from_micros(micros);
        self.micros += 1_000;
        if let Some(pointer) = echo {
            follower.receive(pointer, at(self.micros));
        }
        if plays != self.heard_to_play {
            self.heard_to_play = plays;
            match (self.is_clock, plays) {
                (true, true) => {
                    follower.receive(real_time(RealTime::Continue), at(self.micros));
                    follower.receive(real_time(RealTime::TimingClock), at(self.micros));
                }
                (true, false) => {
                    follower.receive(real_time(RealTime::Stop), at(self.micros));
                }
                (false, true) => {
                    for _ in 0..24 {
                        self.micros += 10_000;
                        follower.receive(quarter_frame(self.quarter_frames), at(self.micros));
                        self.quarter_frames += 1;
                        self.stated = self.quarter_frames;
                    }
                }
                // It falls silent: for 1 s, or, with more on its way, for no longer than it
                // takes to notice.
                (false, false) => {
                    self.micros += if self.in_turn { 200_000 } else { 1_000_000 };
                }
            }
        }
        self.pass(follower, rig);
    }

    /// Lets the app's time come up to the device's, and one block more.
    fn pass(&mut self, follower: &mut DeviceFollower, rig: &mut Rig) {
        rig.block = rig.block.max(self.micros / 10_000 + 1);
        rig.poll(follower);
        rig.render_block();
        self.micros = rig.now().as_micros();
    }

    /// Sends the next message, if one can be.
    fn take(&mut self, follower: &mut DeviceFollower) -> bool {
        let Some(message) = follower.outgoing() else {
            return false;
        };
        follower.mark_sent(&message, Instant::from_micros(self.micros));
        self.obey(&message.packets);
        true
    }
}

/// `places` says to check where the transport of a time code device ends too, and `in_turn` to
/// have the app hear each start and stop.
fn check(
    is_clock: bool,
    echoes: bool,
    places: bool,
    in_turn: bool,
    plays: bool,
    steps: &[(Ask, Then)],
) {
    let mut rig = Rig::new(120.0);
    let config = if is_clock {
        FollowConfig::midi_clock()
    } else {
        FollowConfig::time_code(labels(0, 0, 0, 0))
    };
    let mut follower = rig.follow(controlled(config));
    let mut device = Device {
        is_clock,
        plays,
        beat: 0.0,
        heard_to_play: false,
        in_turn,
        on_its_way: std::collections::VecDeque::new(),
        echoes,
        echo: None,
        micros: 0,
        quarter_frames: 0,
        stated: 0,
    };
    device.say(&mut follower, &mut rig);
    let (mut wants_play, mut beat) = (plays, 0.0);
    // Where a stop of the app that no play has followed may have left the transport: where it was,
    // and where the device had last stated to be.
    let mut left_at = None;
    for (index, &(ask, then)) in steps.iter().enumerate() {
        match ask {
            Ask::Play => {
                wants_play = true;
                left_at = None;
                rig.command(&mut follower, play());
            }
            Ask::Stop => {
                wants_play = false;
                left_at = Some([rig.beat(), device.stated as f64 / 50.0]);
                rig.command(&mut follower, stop());
            }
            Ask::Seek => {
                beat = 4.0 * (index + 1) as f64;
                rig.command(&mut follower, seek(beat));
            }
        }
        match then {
            Then::Wait => {}
            Then::SendOne => {
                device.take(&mut follower);
                device.say(&mut follower, &mut rig);
            }
            Then::SendAll => {
                // Three are due at most.
                for _ in 0..3 {
                    device.take(&mut follower);
                    device.say(&mut follower, &mut rig);
                }
            }
            Then::SendUnheard => while device.take(&mut follower) {},
            Then::HearOne => device.say_oldest(&mut follower, &mut rig),
            Then::SendHearOne => {
                while device.take(&mut follower) {}
                device.say_oldest(&mut follower, &mut rig);
            }
        }
    }
    for _ in 0..4 {
        device.say(&mut follower, &mut rig);
        device.take(&mut follower);
    }
    device.say(&mut follower, &mut rig);
    let case = format_args!("clock {is_clock}, echoing {echoes}, playing {plays}, {steps:?}");
    assert!(
        !follower.has_outgoing() && device.plays == wants_play && device.beat == beat,
        "{case}: due {}, plays {} at beat {}, asked to play {wants_play} at beat {beat}",
        follower.has_outgoing(),
        device.plays,
        device.beat,
    );
    if !is_clock {
        if places {
            let at_rest = left_at.into_iter().flatten().chain([beat]);
            device.check_time_code(&mut follower, &mut rig, at_rest, case);
        }
        return;
    }
    // Its clocks go on for a tenth of a second.
    for block in 0..10 {
        if device.plays && block % 2 == 0 {
            follower.receive(real_time(RealTime::TimingClock), rig.now());
        }
        rig.poll(&mut follower);
        rig.render_block();
    }
    let at = rig.state() == PlayState::Playing;
    // A device that plays has gone on from there.
    let ahead = rig.beat() - device.beat;
    let allowed = if device.plays { 1.0 } else { 0.25 };
    assert!(
        at == device.plays && (-0.25..allowed).contains(&ahead),
        "{case}: the transport plays {at} at beat {}, the device {} at beat {}",
        rig.beat(),
        device.plays,
        device.beat,
    );
}

impl Device {
    /// The device states time for 1.5 s if it plays, and is silent if not.
    fn check_time_code(
        &mut self,
        follower: &mut DeviceFollower,
        rig: &mut Rig,
        at_rest: impl Iterator<Item = f64>,
        case: std::fmt::Arguments<'_>,
    ) {
        for _ in 0..150 {
            if self.plays {
                follower.receive(quarter_frame(self.quarter_frames), rig.now());
                self.quarter_frames += 1;
                self.stated = self.quarter_frames;
            }
            rig.poll(follower);
            rig.render_block();
        }
        let at = rig.state() == PlayState::Playing;
        let stated = self.stated as f64 / 50.0;
        let is_there = (rig.beat() - stated).abs() < 0.5;
        // Where it may rest, but for where the device last stated to be.
        let is_at_rest =
            !self.plays && at_rest.into_iter().any(|at| (rig.beat() - at).abs() < 0.25);
        assert!(
            at == self.plays && (is_there || is_at_rest),
            "{case}: the transport plays {at} at beat {}, the device {} last stated beat {stated}",
            rig.beat(),
            self.plays,
        );
    }
}

fn check_all(
    is_clock: bool,
    echoes: bool,
    places: bool,
    in_turn: bool,
    longest: u32,
    steps: &[(Ask, Then)],
) {
    for length in 1..=longest {
        for number in 0..steps.len().pow(length) {
            let sequence: Vec<_> = (0..length)
                .map(|place| steps[number / steps.len().pow(place) % steps.len()])
                .collect();
            // The end sends all anyway.
            if matches!(sequence.last(), Some((_, Then::SendOne | Then::SendAll))) {
                continue;
            }
            for plays in [true, false] {
                check(is_clock, echoes, places, in_turn, plays, &sequence);
            }
        }
    }
}

#[test]
fn a_device_that_obeys_ends_as_the_app_asked_last() {
    let steps: Vec<(Ask, Then)> = [Ask::Play, Ask::Stop, Ask::Seek]
        .into_iter()
        .flat_map(|ask| {
            [Then::Wait, Then::SendOne, Then::SendAll, Then::SendUnheard].map(|then| (ask, then))
        })
        .collect();
    // Each with a thread of its own, as there are many sequences.
    std::thread::scope(|scope| {
        for (is_clock, echoes, places) in [
            (true, false, true),
            (true, true, true),
            (false, false, false),
            (false, false, true),
        ] {
            let steps = &steps;
            // Fewer where each takes the 1.5 s for a freewheel to end.
            let longest = if places && !is_clock { 3 } else { 4 };
            scope.spawn(move || check_all(is_clock, echoes, places, false, longest, steps));
        }
    });
}

/// The app hears every start and stop, some only after it has sent more. Up to three asks: a
/// fourth takes more than twice as long as all the sequences above.
#[test]
fn a_device_heard_late_ends_as_the_app_asked_last() {
    let steps: Vec<(Ask, Then)> = [Ask::Play, Ask::Stop, Ask::Seek]
        .into_iter()
        .flat_map(|ask| {
            [
                Then::Wait,
                Then::SendUnheard,
                Then::HearOne,
                Then::SendHearOne,
            ]
            .map(|then| (ask, then))
        })
        .collect();
    std::thread::scope(|scope| {
        for is_clock in [true, false] {
            let steps = &steps;
            scope.spawn(move || check_all(is_clock, false, false, true, 3, steps));
        }
    });
}
