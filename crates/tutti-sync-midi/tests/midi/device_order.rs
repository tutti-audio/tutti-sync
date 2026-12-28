//! Every sequence of up to four asks of a `DeviceFollower`, against a device that obeys.
//!
//! The device does what RP-013 says of STOP, DEFERRED PLAY and LOCATE, which leaves it paused,
//! and what MIDI 1.0 says of a Song Position Pointer, which a device that plays ignores. It states
//! what it does in MIDI Clock or time code. Its locate takes no time. A clock device may say back
//! the pointer it was sent, or not. After each ask the app sends nothing, one message, or all, and
//! hears of the device or not. At the end it sends all, and the transport of a clock device must
//! stand or play where the device does.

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
}

struct Device {
    is_clock: bool,
    plays: bool,
    /// The beat it is at.
    beat: f64,
    /// What the app last heard it do.
    heard_to_play: bool,
    /// Whether it says back a pointer it takes, and one it has yet to say.
    echoes: bool,
    echo: Option<Ump>,
    micros: u64,
    quarter_frames: u64,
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
        match bytes[3] {
            0x01 => self.plays = false,
            0x03 => self.plays = true,
            0x44 => {
                let [minutes, seconds, frames, hundredths] =
                    [7, 8, 9, 10].map(|at| f64::from(bytes[at]));
                let time = minutes * 60.0 + seconds + (frames + hundredths / 100.0) / 25.0;
                // At 120 bpm.
                self.beat = time * 2.0;
                self.plays = false;
            }
            other => panic!("command {other}"),
        }
    }

    /// Tells the follower what the device says and does now, if that is new, and lets a block of
    /// the app go by.
    fn say(&mut self, follower: &mut DeviceFollower, rig: &mut Rig) {
        let echo = self.echo.take();
        if echo.is_none() && self.plays == self.heard_to_play {
            return;
        }
        let at = |micros| Instant::from_micros(micros);
        self.micros += 1_000;
        if let Some(pointer) = echo {
            follower.receive(pointer, at(self.micros));
        }
        if self.plays != self.heard_to_play {
            self.heard_to_play = self.plays;
            match (self.is_clock, self.plays) {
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
                    }
                }
                // It falls silent.
                (false, false) => self.micros += 1_000_000,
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

fn check(is_clock: bool, echoes: bool, plays: bool, steps: &[(Ask, Then)]) {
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
        echoes,
        echo: None,
        micros: 0,
        quarter_frames: 0,
    };
    device.say(&mut follower, &mut rig);
    let (mut wants_play, mut beat) = (plays, 0.0);
    for (index, &(ask, then)) in steps.iter().enumerate() {
        match ask {
            Ask::Play => {
                wants_play = true;
                rig.command(&mut follower, play());
            }
            Ask::Stop => {
                wants_play = false;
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

fn check_all(is_clock: bool, echoes: bool, steps: &[(Ask, Then)]) {
    for length in 1..=4u32 {
        for number in 0..steps.len().pow(length) {
            let sequence: Vec<_> = (0..length)
                .map(|place| steps[number / steps.len().pow(place) % steps.len()])
                .collect();
            // The end sends all anyway.
            if matches!(sequence.last(), Some((_, Then::SendOne | Then::SendAll))) {
                continue;
            }
            for plays in [true, false] {
                check(is_clock, echoes, plays, &sequence);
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
        for (is_clock, echoes) in [(true, false), (true, true), (false, false)] {
            let steps = &steps;
            scope.spawn(move || check_all(is_clock, echoes, steps));
        }
    });
}
