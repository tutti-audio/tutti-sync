use assert_no_alloc::{AllocDisabler, assert_no_alloc};
use tutti_sync_midi::tutti_midi1::system::{Common, Message, RealTime};
use tutti_sync_midi::tutti_midi1::{U7, U14};
use tutti_sync_midi::tutti_sync::tutti_ump::Instant;
use tutti_sync_midi::tutti_universal_sysex::mtc::{Rate, TimeCode};
use tutti_sync_midi::tutti_universal_sysex::sample_dump::{Handshake, HandshakeFlag};
use tutti_sync_midi::{ClockReader, MtcReader};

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
        core::hint::black_box(reader.expire(Instant::from_micros(micros)));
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
        core::hint::black_box(reader.expire(Instant::from_micros(10_000_000)));
        core::hint::black_box((reader.deadline(), reader.time_code(), reader.counts()));
    });
}
