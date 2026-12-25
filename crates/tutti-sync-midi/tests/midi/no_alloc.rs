use assert_no_alloc::{AllocDisabler, assert_no_alloc};
use tutti_sync_midi::ClockReader;
use tutti_sync_midi::tutti_midi1::U14;
use tutti_sync_midi::tutti_midi1::system::{Common, Message, RealTime};
use tutti_sync_midi::tutti_sync::tutti_ump::Instant;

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
