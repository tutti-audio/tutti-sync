use assert_no_alloc::{AllocDisabler, assert_no_alloc};
use tutti_sync_midi::tutti_midi1::system::{Common, Message, RealTime};
use tutti_sync_midi::tutti_midi1::{U7, U14};
use tutti_sync_midi::tutti_sync::tutti_ump::Instant;
use tutti_sync_midi::tutti_universal_sysex::DeviceId;
use tutti_sync_midi::tutti_universal_sysex::mtc::{Rate, TimeCode};
use tutti_sync_midi::tutti_universal_sysex::sample_dump::{Handshake, HandshakeFlag};
use tutti_sync_midi::{ClockReader, MmcReader, MtcReader};

#[global_allocator]
static ALLOCATOR: AllocDisabler = AllocDisabler;

/// Every message the reader acts on, over a lock, a loss and a return.
#[test]
fn reading_messages_does_not_allocate() {
    let clock = Message::RealTime(RealTime::TimingClock);
    let messages = [
        Message::RealTime(RealTime::Stop),
        Message::Common(Common::SongPositionPointer(U14::new(8).unwrap())),
        Message::RealTime(RealTime::Continue),
        clock,
        Message::RealTime(RealTime::Start),
        clock,
        Message::RealTime(RealTime::Reset),
    ];
    let mut reader = ClockReader::new();
    assert_no_alloc(|| {
        let mut micros = 0;
        reader.read(Message::RealTime(RealTime::Start), Instant::from_micros(0));
        for _ in 0..48 {
            reader.read(clock, Instant::from_micros(micros));
            micros += 20_833;
        }
        micros += 1_000_000;
        core::hint::black_box(reader.on_timeout(Instant::from_micros(micros)));
        for message in messages.into_iter().cycle().take(28) {
            micros += 20_833;
            core::hint::black_box(reader.read(message, Instant::from_micros(micros)));
        }
        core::hint::black_box((reader.deadline(), reader.counts()));
    });
}

/// A lock, a standing source, a move, a Full Message, a NAK, reverse, a loss and a return.
#[test]
fn reading_time_code_does_not_allocate() {
    let mut reader = MtcReader::new(crate::mtc::labels(1, 0, 0, 0));
    let handshake = Handshake {
        flag: HandshakeFlag::Nak,
        packet: U7::new(0).unwrap(),
    };
    let pieces = |count: u64| {
        TimeCode::from_frame_count(count, Rate::Fps25)
            .quarter_frames()
            .frames()
    };
    assert_no_alloc(|| {
        let mut micros = 0;
        let mut now = || {
            micros += 10_000;
            Instant::from_micros(micros)
        };
        for count in [100, 102, 104, 104, 104, 106, 900, 902] {
            for piece in pieces(count) {
                core::hint::black_box(reader.quarter_frame(piece, now()));
            }
        }
        let cue = TimeCode::from_frame_count(2000, Rate::Fps25);
        core::hint::black_box(reader.full_message(cue, now()));
        for piece in pieces(2000) {
            core::hint::black_box(reader.quarter_frame(piece, now()));
        }
        core::hint::black_box(reader.handshake(handshake, now()));
        for count in [300, 298, 296] {
            for piece in pieces(count).into_iter().rev() {
                core::hint::black_box(reader.quarter_frame(piece, now()));
            }
        }
        for count in [300, 302, 304] {
            for piece in pieces(count) {
                core::hint::black_box(reader.quarter_frame(piece, now()));
            }
        }
        core::hint::black_box(reader.on_timeout(Instant::from_micros(10_000_000)));
        core::hint::black_box((reader.deadline(), reader.time_code(), reader.counts()));
    });
}

/// A plain message, a group, a command in error and a segmented string.
#[test]
fn reading_machine_control_does_not_allocate() {
    let mut reader = MmcReader::new(DeviceId::new(1).unwrap(), crate::mtc::labels(1, 0, 0, 0));
    let commands: [&[u8]; 6] = [
        &[0x52, 0x03, 0x00, 0x10, 0x01],
        &[0x44, 0x06, 0x01, 0x61, 0x02, 0x08, 0x14, 0x00, 0x03],
        &[0x02, 0x44, 0x06, 0x01],
        &[0x53, 0x05, 0x42, 0x44, 0x06, 0x01, 0x61],
        &[0x53, 0x05, 0x01, 0x02, 0x08, 0x14, 0x00],
        &[0x53, 0x04, 0x00, 0x03, 0x01, 0x09],
    ];
    let messages = commands.map(|commands| crate::mmc::message(0x7F, commands));
    let requests = assert_no_alloc(|| {
        let mut requests = 0;
        for message in &messages {
            requests += reader.message(message).count();
        }
        core::hint::black_box(reader.ignored());
        requests
    });
    assert_eq!(requests, 7);
}
