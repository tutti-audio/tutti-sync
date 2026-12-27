//! The Machine Control reader. The bytes are RP-013's: the Appendix A examples, the group
//! messages of p. 39 and of example 3, and the segment framing of pp. 5 and 6.

use tutti_sync_midi::tutti_sync::tutti_ump::sysex7;
use tutti_sync_midi::tutti_sync::tutti_units::Seconds;
use tutti_sync_midi::tutti_universal_sysex::mtc::Labels;
use tutti_sync_midi::tutti_universal_sysex::{DeviceId, Read, read};
use tutti_sync_midi::{MmcReader, MmcRequest};

use crate::mtc::labels;

/// A drop-frame frame.
const DROP: f64 = 1001.0 / 30_000.0;

fn reader(device: u8, origin: Labels) -> MmcReader {
    MmcReader::new(DeviceId::new(device).unwrap(), origin)
}

/// The message `F0 7F <to> 06 <commands> F7`.
pub(crate) fn message(to: u8, commands: &[u8]) -> Read {
    let mut bytes = vec![0xF0, 0x7F, to, 0x06];
    bytes.extend_from_slice(commands);
    bytes.push(0xF7);
    read(sysex7::Message::try_from(&bytes[..]).unwrap())
}

fn send(reader: &mut MmcReader, to: u8, commands: &[u8]) -> Vec<MmcRequest> {
    reader.message(&message(to, commands)).collect()
}

fn located(requests: &[MmcRequest]) -> f64 {
    let [MmcRequest::Locate(time), ..] = requests else {
        panic!("{requests:?}");
    };
    time.get()
}

/// Appendix A, example 1: a tape transport's session, with its Device ID of `01`.
#[test]
fn example_1() {
    use MmcRequest::{FastForward, Locate, Pause, Play, RecordExit, RecordStrobe, Stop};
    let mut reader = reader(1, labels(0, 0, 0, 0));
    let mut sent = |commands: &[u8]| (send(&mut reader, 1, commands), reader.losses().refused);

    assert_eq!(sent(&[0x03]), (vec![Play], 0));
    assert_eq!(sent(&[0x01]), (vec![Stop], 0));
    // WRITE SELECTED TIME CODE, to reset the counter.
    let write = [0x40, 0x06, 0x01, 0x60, 0x00, 0x00, 0x20, 0x00];
    assert_eq!(sent(&write), (vec![], 0));
    assert_eq!(sent(&[0x04]), (vec![FastForward], 0));
    assert_eq!(sent(&[0x06]), (vec![RecordStrobe], 0));
    assert_eq!(sent(&[0x07]), (vec![RecordExit], 0));
    // "Return to locate point and play": LOCATE [I/F] from GP0, then DEFERRED PLAY.
    // GP0 was never written, so the LOCATE is refused.
    assert_eq!(sent(&[0x44, 0x02, 0x00, 0x08, 0x03]), (vec![Play], 1));
    // "Return to Zero".
    let zero = [0x44, 0x06, 0x01, 0x60, 0x00, 0x00, 0x00, 0x00];
    let (requests, refused) = sent(&zero);
    // A finished locate enters PAUSE (RP-013 p.29 note 4).
    assert_eq!(requests, [Locate(Seconds::new(0.0)), Pause]);
    assert_eq!(refused, 1);
}

/// Appendix A, example 2A: the review locates to 01:02:08:20 and plays.
#[test]
fn a_locate_is_counted_from_the_origin() {
    let mut reader = reader(1, labels(1, 0, 0, 0));
    let review = [0x44, 0x06, 0x01, 0x61, 0x02, 0x08, 0x14, 0x00, 0x03];
    let requests = send(&mut reader, 1, &review);
    assert!((located(&requests) - (128.0 + 20.0 / 30.0)).abs() < 1e-9);
    assert_eq!(requests[1..], [MmcRequest::Play]);
}

/// A target has its own rate, and subframes of a hundredth of a frame.
#[test]
fn a_locate_is_converted_at_its_own_rate() {
    let mut reader = reader(1, labels(0, 0, 0, 0));
    let mut at = |hr: u8, mn: u8, sc: u8, fr: u8, ff: u8| {
        located(&send(
            &mut reader,
            1,
            &[0x44, 0x06, 0x01, hr, mn, sc, fr, ff],
        ))
    };
    // 24, 25 and 30 frames a second: 2 s and 12.5 frames.
    for (hr, rate) in [(0x00, 24.0), (0x20, 25.0), (0x60, 30.0)] {
        let time = at(hr, 0, 2, 12, 50);
        assert!((time - (2.0 + 12.5 / rate)).abs() < 1e-9, "{rate}: {time}");
    }
    // Drop frame: ten minutes are 17 982 frames (RP-004).
    let time = at(0x40, 10, 0, 0, 25);
    assert!((time - 17_982.25 * DROP).abs() < 1e-9, "{time}");
}

/// A target half a day or more past the origin is taken for one before it.
#[test]
fn a_locate_goes_the_nearer_way_round_midnight() {
    let mut reader = reader(1, labels(0, 0, 1, 0));
    // 23:59:59:00 at 30 frames a second.
    let requests = send(
        &mut reader,
        1,
        &[0x44, 0x06, 0x01, 0x77, 0x3B, 0x3B, 0x00, 0x00],
    );
    assert!((located(&requests) - -2.0).abs() < 1e-9);
    reader.set_origin(labels(23, 59, 59, 0));
    let requests = send(
        &mut reader,
        1,
        &[0x44, 0x06, 0x01, 0x60, 0x00, 0x01, 0x00, 0x00],
    );
    assert!((located(&requests) - 2.0).abs() < 1e-9);
}

/// The transport commands, several in one message, in their order.
#[test]
fn one_message_may_ask_several_things() {
    use MmcRequest::{Pause, Play, RecordExit, RecordPause, Rewind, Stop};
    let mut reader = reader(1, labels(0, 0, 0, 0));
    let commands = [0x02, 0x09, 0x05, 0x08, 0x07, 0x01];
    assert_eq!(
        send(&mut reader, 1, &commands),
        [Play, Pause, Rewind, RecordPause, RecordExit, Stop]
    );
    assert_eq!(reader.losses().refused, 0);
}

/// A command that is not carried out because of an error is counted: here CHASE with no time
/// code and a LOCATE to a blank one. EJECT, COMMAND ERROR RESET and SHUTTLE are carried out and
/// ask the app nothing it is told of.
#[test]
fn other_commands_are_counted() {
    let mut reader = reader(1, labels(0, 0, 0, 0));
    // EJECT, CHASE, COMMAND ERROR RESET, SHUTTLE, a blank LOCATE target.
    let commands = [
        0x0A, 0x0B, 0x0C, 0x47, 0x03, 0x01, 0x00, 0x00, 0x44, 0x06, 0x01, 0x60, 0x00, 0x40, 0x00,
        0x00,
    ];
    assert_eq!(send(&mut reader, 1, &commands), []);
    assert_eq!(reader.losses().refused, 2);
}

/// A command in error is counted; those before it are given.
#[test]
fn a_command_in_error_is_counted() {
    let mut reader = reader(1, labels(0, 0, 0, 0));
    // LOCATE says it has six bytes and has one.
    assert_eq!(
        send(&mut reader, 1, &[0x02, 0x44, 0x06, 0x01]),
        [MmcRequest::Play]
    );
    assert_eq!(reader.losses().refused, 1);
}

/// A device answers to its own ID and the all-call, and passes over another's without
/// counting it.
#[test]
fn a_message_for_another_device_asks_nothing() {
    let mut reader = reader(1, labels(0, 0, 0, 0));
    assert_eq!(send(&mut reader, 1, &[0x02]), [MmcRequest::Play]);
    assert_eq!(send(&mut reader, 0x7F, &[0x01]), [MmcRequest::Stop]);
    assert_eq!(send(&mut reader, 2, &[0x02, 0x0A]), []);
    assert_eq!(reader.losses().refused, 0);
}

/// Example 3 puts devices `01` and `02` in group `7C`; p. 39's note 4 takes all devices out of
/// all groups.
#[test]
fn a_device_answers_to_its_groups() {
    let assign = [0x0D, 0x52, 0x04, 0x00, 0x7C, 0x01, 0x02];
    let dis_assign = [0x52, 0x03, 0x01, 0x7F, 0x7F];
    let mut member = reader(2, labels(0, 0, 0, 0));
    let mut other = reader(3, labels(0, 0, 0, 0));
    for device in [&mut member, &mut other] {
        assert_eq!(send(device, 0x7C, &[0x02]), []);
        assert_eq!(send(device, 0x7F, &assign), [MmcRequest::Reset]);
    }
    assert_eq!(send(&mut member, 0x7C, &[0x02]), [MmcRequest::Play]);
    assert_eq!(send(&mut other, 0x7C, &[0x02]), []);
    assert_eq!(send(&mut member, 0x7F, &dis_assign), []);
    assert_eq!(send(&mut member, 0x7C, &[0x02]), []);
    assert_eq!(member.losses().refused + other.losses().refused, 0);
}

/// MMC RESET takes a device out of its groups, and leaving one group leaves the others.
#[test]
fn groups_are_left_one_at_a_time_or_by_a_reset() {
    let mut reader = reader(1, labels(0, 0, 0, 0));
    for group in [0x10, 0x11] {
        send(&mut reader, 0x7F, &[0x52, 0x03, 0x00, group, 0x01]);
    }
    // Another device leaves: this one stays.
    send(&mut reader, 0x7F, &[0x52, 0x03, 0x01, 0x10, 0x02]);
    assert_eq!(send(&mut reader, 0x10, &[0x02]), [MmcRequest::Play]);
    send(&mut reader, 0x7F, &[0x52, 0x03, 0x01, 0x10, 0x01]);
    assert_eq!(send(&mut reader, 0x10, &[0x02]), []);
    assert_eq!(send(&mut reader, 0x11, &[0x02]), [MmcRequest::Play]);
    assert_eq!(send(&mut reader, 0x11, &[0x0D]), [MmcRequest::Reset]);
    assert_eq!(send(&mut reader, 0x11, &[0x02]), []);
}

/// pp. 5 and 6: three segments, numbered 2 (the first), 1 and 0.
const FIRST: [u8; 7] = [0x53, 0x05, 0x42, 0x44, 0x06, 0x01, 0x61];
const SECOND: [u8; 7] = [0x53, 0x05, 0x01, 0x02, 0x08, 0x14, 0x00];
const THIRD: [u8; 6] = [0x53, 0x04, 0x00, 0x03, 0x01, 0x09];

#[test]
fn a_segmented_string_is_acted_on_when_complete() {
    use MmcRequest::{Pause, Play, Stop};
    let mut reader = reader(1, labels(1, 0, 0, 0));
    assert_eq!(send(&mut reader, 1, &FIRST), []);
    // Neither another device's message nor a WAIT ends it.
    send(&mut reader, 2, &[0x01]);
    assert_eq!(send(&mut reader, 1, &[0x7C]), []);
    assert_eq!(send(&mut reader, 1, &SECOND), []);
    let requests = send(&mut reader, 1, &THIRD);
    assert!((located(&requests) - (128.0 + 20.0 / 30.0)).abs() < 1e-9);
    assert_eq!(requests[1..], [Play, Stop, Pause]);
    // A WAIT is no loss.
    assert_eq!(reader.losses().refused, 0);
}

/// A segment with no first, and a normal message between two segments (p. 40).
#[test]
fn a_broken_segmented_string_is_counted() {
    let mut reader = reader(1, labels(0, 0, 0, 0));
    assert_eq!(send(&mut reader, 1, &THIRD), []);
    assert_eq!(reader.losses().refused, 1);
    send(&mut reader, 1, &FIRST);
    assert_eq!(send(&mut reader, 1, &[0x01]), [MmcRequest::Stop]);
    assert_eq!(send(&mut reader, 1, &SECOND), []);
    assert_eq!(reader.losses().refused, 2);
}

/// What a message does to the reader is done whether or not its requests are read.
#[test]
fn an_unread_message_still_takes_effect() {
    let mut reader = reader(1, labels(0, 0, 0, 0));
    let assign = message(0x7F, &[0x52, 0x03, 0x00, 0x10, 0x01, 0x0A]);
    let _ = reader.message(&assign);
    assert_eq!(reader.losses().refused, 0);
    assert_eq!(send(&mut reader, 0x10, &[0x02]), [MmcRequest::Play]);
}

/// A message that is not Machine Control asks nothing.
#[test]
fn other_messages_ask_nothing() {
    let mut reader = reader(1, labels(0, 0, 0, 0));
    // A time code Full Message.
    let bytes = [0xF0, 0x7F, 0x7F, 0x01, 0x01, 0x61, 0x02, 0x03, 0x04, 0xF7];
    let full = read(sysex7::Message::try_from(&bytes[..]).unwrap());
    assert_eq!(reader.message(&full).count(), 0);
    assert_eq!(reader.losses().refused, 0);
}
