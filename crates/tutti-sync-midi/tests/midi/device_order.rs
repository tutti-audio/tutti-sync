//! Every sequence of up to four asks of a `DeviceFollower`, against a device that obeys.
//!
//! The device does what RP-013 says of STOP, DEFERRED PLAY and LOCATE, which leaves it paused,
//! and what MIDI 1.0 says of a Song Position Pointer, which a device that plays ignores. It states
//! what it does in MIDI Clock or time code. Its locate takes no time. After each ask the app sends
//! nothing, one message, or all, and hears of the device or not. At the end it sends all.

use tutti_sync_midi::tutti_midi1::system::{Common, Message as System, RealTime};
use tutti_sync_midi::tutti_sync::tutti_units::{Frame, Samples};
use tutti_sync_midi::tutti_ump::{Instant, Message, Ump};
use tutti_sync_midi::{DeviceFollower, FollowConfig, RenderPosition};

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

    /// Tells the follower what the device does now, if that is new.
    fn say(&mut self, follower: &mut DeviceFollower, rig: &mut Rig) {
        if self.plays == self.heard_to_play {
            return;
        }
        self.heard_to_play = self.plays;
        self.micros += 1_000_000;
        let at = |micros| Instant::from_micros(micros);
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
            (false, false) => {
                let position = RenderPosition::new(Frame::ZERO, Samples::ZERO);
                follower.poll(&mut rig.machine, &position, at(self.micros));
            }
        }
    }

    /// Sends the next message, if one can be.
    fn take(&mut self, follower: &mut DeviceFollower) -> bool {
        let Some(message) = follower.outgoing() else {
            return false;
        };
        follower.mark_sent(&message);
        self.obey(&message.packets);
        true
    }
}

fn check(is_clock: bool, plays: bool, steps: &[(Ask, Then)]) {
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
    follower.clear_outgoing();
    let left = follower.losses().messages.refused;
    assert!(
        left == 0 && device.plays == wants_play && device.beat == beat,
        "clock {is_clock}, playing {plays}, {steps:?}: {left} left, plays {} at beat {}, \
         asked to play {wants_play} at beat {beat}",
        device.plays,
        device.beat,
    );
}

#[test]
fn a_device_that_obeys_ends_as_the_app_asked_last() {
    let steps: Vec<(Ask, Then)> = [Ask::Play, Ask::Stop, Ask::Seek]
        .into_iter()
        .flat_map(|ask| {
            [Then::Wait, Then::SendOne, Then::SendAll, Then::SendUnheard].map(|then| (ask, then))
        })
        .collect();
    for length in 1..=4u32 {
        for number in 0..steps.len().pow(length) {
            let sequence: Vec<_> = (0..length)
                .map(|place| steps[number / steps.len().pow(place) % steps.len()])
                .collect();
            // The end sends all anyway.
            if matches!(sequence.last(), Some((_, Then::SendOne | Then::SendAll))) {
                continue;
            }
            for is_clock in [true, false] {
                for plays in [true, false] {
                    check(is_clock, plays, &sequence);
                }
            }
        }
    }
}
