//! What a `DeviceFollower` asks of its device, as Machine Control. The bytes are RP-013's: the
//! command codes of its examples, and the Standard Time Code of p. 7.

use tutti_sync_midi::tutti_sync::tutti_timeline::{At, Command, StopMode};
use tutti_sync_midi::tutti_sync::tutti_units::{Beat, Seconds};
use tutti_sync_midi::tutti_ump::{Group, Message, sysex7};
use tutti_sync_midi::tutti_universal_sysex::mtc::{Labels, Rate};
use tutti_sync_midi::tutti_universal_sysex::{DeviceId, read};
use tutti_sync_midi::{FollowConfig, MachineControl, MmcReader, MmcRequest};

use crate::device::Rig;
use crate::mtc::labels;

/// A payload as it goes on the wire.
fn framed(payload: &[u8]) -> Vec<u8> {
    let mut bytes = vec![0xF0];
    bytes.extend_from_slice(payload);
    bytes.push(0xF7);
    bytes
}

/// What a device `01`, set to `rate`, is sent for `command` of an app at 120 bpm that follows
/// from `origin`: beat `n` is `n / 2` seconds in.
fn sent(command: Command, origin: Labels, rate: Rate) -> Vec<u8> {
    let mut rig = Rig::new(120.0);
    let mut config = FollowConfig::time_code(origin);
    let device = DeviceId::new(1).unwrap().into();
    config.control = Some(MachineControl::new(device, Group::MIN, rate));
    let mut follower = rig.follow(config);
    rig.command(&mut follower, command);
    let message = follower.outgoing().unwrap();
    let mut bytes = Vec::new();
    for packet in message.packets {
        let Ok(Message::SysEx7(_, packet)) = Message::try_from(packet) else {
            panic!("not System Exclusive: {packet:?}");
        };
        bytes.extend_from_slice(packet.bytes());
    }
    framed(&bytes)
}

fn locate(beat: f64, origin: Labels, rate: Rate) -> Vec<u8> {
    let command = Command::Seek {
        to: Beat::new(beat),
        at: At::NextBlock,
    };
    sent(command, origin, rate)
}

#[test]
fn play_is_deferred_play_and_stop_is_stop() {
    let midnight = labels(0, 0, 0, 0);
    let play = Command::Play { at: At::NextBlock };
    let stop = Command::Stop {
        at: At::NextBlock,
        mode: StopMode::Pause,
    };
    assert_eq!(
        sent(play, midnight, Rate::Fps25),
        [0xF0, 0x7F, 0x01, 0x06, 0x03, 0xF7]
    );
    assert_eq!(
        sent(stop, midnight, Rate::Fps25),
        [0xF0, 0x7F, 0x01, 0x06, 0x01, 0xF7]
    );
}

/// The time code is the origin plus the beat's time, at the device's rate, with subframes.
#[test]
fn a_locate_states_the_time_code_of_the_beat() {
    let target = |time: [u8; 5]| {
        let mut payload = vec![0x7F, 0x01, 0x06, 0x44, 0x06, 0x01];
        payload.extend(time);
        framed(&payload)
    };
    // 2.05 s after 01:00:00:00 at 25: one frame and a quarter past the second second.
    assert_eq!(
        locate(4.1, labels(1, 0, 0, 0), Rate::Fps25),
        target([0x21, 0x00, 0x02, 0x01, 0x19])
    );
    // Past midnight.
    assert_eq!(
        locate(4.0, labels(23, 59, 59, 0), Rate::Fps30),
        target([0x60, 0x00, 0x01, 0x00, 0x00])
    );
    // A second before beat 0, from midnight.
    assert_eq!(
        locate(-2.0, labels(0, 0, 0, 0), Rate::Fps30),
        target([0x77, 0x3B, 0x3B, 0x00, 0x00])
    );
    // 600 s are 17 982.018 drop frames: ten minutes and 2 hundredths.
    assert_eq!(
        locate(1200.0, labels(0, 0, 0, 0), Rate::Fps30DropFrame),
        target([0x40, 0x0A, 0x00, 0x00, 0x02])
    );
    // 2 s after the origin, to the nearest hundredth, is where the reader puts it.
    let mut reader = MmcReader::new(DeviceId::new(1).unwrap(), labels(1, 0, 0, 0));
    let bytes = locate(4.0, labels(1, 0, 0, 0), Rate::Fps24);
    let message = read(sysex7::Message::try_from(&bytes[..]).unwrap());
    // A finished locate enters PAUSE (RP-013 p.29 note 4).
    let asked = [MmcRequest::Locate(Seconds::new(2.0)), MmcRequest::Pause];
    assert!(reader.receive(&message).eq(asked));
}
