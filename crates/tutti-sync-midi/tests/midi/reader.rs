use tutti_sync_midi::ClockReader;
use tutti_sync_midi::tutti_midi1::U14;
use tutti_sync_midi::tutti_midi1::system::{Common, Message, RealTime};
use tutti_sync_midi::tutti_sync::tutti_ump::Instant;
use tutti_sync_midi::tutti_sync::tutti_units::Beat;
use tutti_sync_midi::tutti_sync::{Position, Reading, SourceEvent};

/// The period of a Timing Clock at 120 bpm: 1/48 s.
const PERIOD: f64 = 1.0 / 48.0;

/// The instant of clock `n` of a train at 120 bpm.
fn at(n: f64) -> Instant {
    Instant::from_micros((n * PERIOD * 1e6).round() as u64)
}

fn clock() -> Message {
    Message::RealTime(RealTime::TimingClock)
}

fn start() -> Message {
    Message::RealTime(RealTime::Start)
}

fn stop() -> Message {
    Message::RealTime(RealTime::Stop)
}

fn resume() -> Message {
    Message::RealTime(RealTime::Continue)
}

fn pointer(midi_beats: u16) -> Message {
    Message::Common(Common::SongPositionPointer(U14::new(midi_beats).unwrap()))
}

/// Gives the clocks `numbers` and returns the position of the last reading.
fn feed(reader: &mut ClockReader, numbers: core::ops::Range<u32>) -> Option<f64> {
    let mut beat = None;
    for n in numbers {
        for event in reader.receive(clock(), at(f64::from(n))) {
            if let SourceEvent::Timing {
                reading: Reading::Song { beat: read, .. },
                ..
            } = event
            {
                beat = read.map(Beat::get);
            }
        }
    }
    beat
}

/// A reader of a source that started on clock 0 and has sent `clocks` clocks.
fn playing(clocks: u32) -> ClockReader {
    let mut reader = ClockReader::new();
    reader.receive(start(), at(0.0));
    feed(&mut reader, 0..clocks);
    reader
}

fn assert_beat(beat: Option<f64>, clocks: f64) {
    let beat = beat.unwrap();
    assert!(
        (beat - clocks / 24.0).abs() < 1e-5,
        "beat {beat}, expected clock {clocks}"
    );
}

/// The one event of `events` that is a start, and its beat.
fn started(events: &[SourceEvent]) -> f64 {
    match events {
        [
            SourceEvent::Start {
                position: Position::Song(beat),
                ..
            },
            SourceEvent::Timing { .. },
        ] => beat.get(),
        _ => panic!("not a start: {events:?}"),
    }
}

#[test]
fn a_start_takes_effect_on_the_next_clock() {
    let mut reader = ClockReader::new();
    assert_eq!(feed(&mut reader, 0..10), None);
    assert!(reader.receive(start(), at(10.0)).is_empty());
    let events = reader.receive(clock(), at(10.0));
    assert_eq!(started(&events), 0.0);
    assert!(matches!(
        events[1],
        SourceEvent::Timing {
            reading: Reading::Song {
                beat: Some(Beat::ZERO),
                ..
            },
            ..
        }
    ));
    assert_beat(feed(&mut reader, 11..59), 48.0);
}

/// Before two clocks a period apart there is no tempo.
#[test]
fn a_tempo_comes_with_the_first_period() {
    let mut reader = ClockReader::new();
    let first = reader.receive(clock(), at(0.0));
    assert!(matches!(
        first[..],
        [SourceEvent::Timing {
            reading: Reading::Song { tempo: None, .. },
            ..
        }]
    ));
    let second = reader.receive(clock(), at(1.0));
    let [
        SourceEvent::Timing {
            reading: Reading::Song {
                tempo: Some(tempo), ..
            },
            locked,
            ..
        },
    ] = second[..]
    else {
        panic!("{second:?}");
    };
    assert!((tempo.get() - 120.0).abs() < 0.01);
    assert!(!locked);
}

/// Clock 0 is beat 0, so a Stop after 48 clocks leaves the source on beat 2, and Continue
/// starts there. Clocks sent while stopped give the tempo and no position.
#[test]
fn a_continue_resumes_where_the_stop_left_the_source() {
    let mut reader = playing(48);
    let events = reader.receive(stop(), at(47.5));
    assert_eq!(
        events[..],
        [SourceEvent::Stop {
            at: at(47.5),
            position: Some(Position::Song(Beat::new(2.0)))
        }]
    );
    let idle = reader.receive(clock(), at(48.0));
    assert!(matches!(
        idle[..],
        [SourceEvent::Timing {
            reading: Reading::Song {
                beat: None,
                tempo: Some(_)
            },
            ..
        }]
    ));
    assert_eq!(feed(&mut reader, 49..60), None);
    reader.receive(resume(), at(59.5));
    let events = reader.receive(clock(), at(60.0));
    assert_eq!(started(&events), 2.0);
    assert_beat(feed(&mut reader, 61..85), 48.0 + 24.0);
}

#[test]
fn a_pointer_moves_a_stopped_source() {
    let mut reader = ClockReader::new();
    feed(&mut reader, 0..4);
    let events = reader.receive(pointer(10), at(4.0));
    assert_eq!(
        events[..],
        [SourceEvent::Locate {
            position: Position::Song(Beat::new(2.5))
        }]
    );
    reader.receive(resume(), at(4.5));
    assert_eq!(started(&reader.receive(clock(), at(5.0))), 2.5);
    assert_beat(feed(&mut reader, 6..29), 60.0 + 23.0);
    // A Start is from the top, whatever the pointer said.
    reader.receive(stop(), at(28.5));
    reader.receive(pointer(10), at(29.0));
    reader.receive(start(), at(29.5));
    assert_eq!(started(&reader.receive(clock(), at(30.0))), 0.0);
}

/// Between a Continue and its clock the source has not moved yet.
#[test]
fn a_pointer_after_a_continue_moves_where_it_starts() {
    let mut reader = playing(12);
    reader.receive(stop(), at(11.5));
    reader.receive(resume(), at(12.0));
    reader.receive(pointer(16), at(12.2));
    assert_eq!(started(&reader.receive(clock(), at(13.0))), 4.0);
}

#[test]
fn a_pointer_while_playing_is_counted_and_not_acted_on() {
    let mut reader = playing(24);
    assert!(reader.receive(pointer(64), at(23.5)).is_empty());
    assert_beat(feed(&mut reader, 24..48), 47.0);
    reader.receive(stop(), at(47.5));
    reader.receive(start(), at(47.6));
    assert!(reader.receive(pointer(64), at(47.7)).is_empty());
    assert_eq!(started(&reader.receive(clock(), at(48.0))), 0.0);
    assert_eq!(reader.counts().ignored_pointers, 2);
}

/// A Start is playing already, before its clock.
#[test]
fn a_pointer_after_a_start_is_not_acted_on() {
    let mut reader = ClockReader::new();
    reader.receive(start(), at(0.0));
    assert!(reader.receive(pointer(64), at(0.5)).is_empty());
    assert_eq!(started(&reader.receive(clock(), at(1.0))), 0.0);
    assert_eq!(reader.counts().ignored_pointers, 1);
}

#[test]
fn a_stop_before_its_clock_cancels_a_start() {
    let mut reader = ClockReader::new();
    reader.receive(start(), at(0.0));
    assert!(reader.receive(stop(), at(0.5)).is_empty());
    let events = reader.receive(clock(), at(1.0));
    assert!(matches!(
        events[..],
        [SourceEvent::Timing {
            reading: Reading::Song { beat: None, .. },
            ..
        }]
    ));
}

/// M1 p. 32: redundant commands are ignored.
#[test]
fn a_start_or_a_continue_while_playing_does_nothing() {
    let mut reader = playing(36);
    reader.receive(resume(), at(35.5));
    assert_beat(feed(&mut reader, 36..48), 47.0);
    reader.receive(start(), at(47.5));
    assert_beat(feed(&mut reader, 48..60), 59.0);
}

/// M1 p. 28: a pointer of 4, a Continue and 3 clocks leave the receiver on the 27th clock of
/// the song, the first being clock 0.
#[test]
fn a_pointer_a_continue_and_three_clocks_give_the_27th_clock() {
    let mut reader = ClockReader::new();
    reader.receive(pointer(4), at(0.0));
    reader.receive(resume(), at(0.5));
    assert_beat(feed(&mut reader, 1..4), 26.0);
}

/// M1 p. 33: a System Reset stops playback and sets the song position to 0.
#[test]
fn a_reset_stops_the_source_at_the_start() {
    let reset = Message::RealTime(RealTime::Reset);
    let mut reader = playing(48);
    assert_eq!(
        reader.receive(reset, at(47.5))[..],
        [SourceEvent::Stop {
            at: at(47.5),
            position: Some(Position::Song(Beat::ZERO))
        }]
    );
    reader.receive(pointer(16), at(47.6));
    assert_eq!(
        reader.receive(reset, at(47.7))[..],
        [SourceEvent::Locate {
            position: Position::Song(Beat::ZERO)
        }]
    );
    reader.receive(resume(), at(47.8));
    assert_eq!(started(&reader.receive(clock(), at(48.0))), 0.0);
}

/// Clocks sent while stopped are on one grid; the clock after a Start half a period off it is
/// taken as the new phase, not as jitter on the old one.
#[test]
fn the_start_clock_sets_the_phase_anew() {
    let mut reader = ClockReader::new();
    feed(&mut reader, 0..48);
    reader.receive(start(), at(48.0));
    let events = reader.receive(clock(), at(48.5));
    assert_eq!(started(&events), 0.0);
    assert!(matches!(
        events[1],
        SourceEvent::Timing {
            reading: Reading::Song {
                beat: Some(Beat::ZERO),
                ..
            },
            ..
        }
    ));
    let mut second = None;
    for event in reader.receive(clock(), at(49.5)) {
        if let SourceEvent::Timing {
            reading: Reading::Song { beat, .. },
            ..
        } = event
        {
            second = beat.map(Beat::get);
        }
    }
    assert_beat(second, 1.0);
}

/// Four periods are under the least silence, 100 ms.
#[test]
fn silence_while_playing_is_a_loss_at_the_deadline() {
    let mut reader = playing(48);
    let last = at(47.0);
    let deadline = Instant::from_micros(last.as_micros() + 100_000);
    assert_eq!(reader.deadline(), Some(deadline));
    assert_eq!(
        reader.on_timeout(Instant::from_micros(deadline.as_micros() - 1)),
        None
    );
    assert_eq!(
        reader.on_timeout(deadline),
        Some(SourceEvent::Lost { at: deadline })
    );
    assert_eq!(reader.on_timeout(deadline), None);
    assert_eq!(reader.deadline(), None);
}

#[test]
fn silence_while_stopped_is_no_loss() {
    let mut reader = ClockReader::new();
    feed(&mut reader, 0..48);
    assert_eq!(reader.deadline(), None);
    assert_eq!(reader.on_timeout(at(480.0)), None);
}

/// The source goes on through a silence of half a second: when its clocks return, the position
/// is as if none had been lost.
#[test]
fn the_position_after_a_silence_counts_it() {
    let mut reader = playing(48);
    let events = reader.receive(clock(), at(72.0));
    assert!(matches!(events[0], SourceEvent::Lost { .. }));
    assert!(matches!(
        events[1],
        SourceEvent::Timing {
            reading: Reading::Song { beat: None, .. },
            ..
        }
    ));
    assert_beat(feed(&mut reader, 73..97), 96.0);
}

/// A cable pulled while the source stops: its Stop is never heard. The Continue that follows
/// says it stopped, and starts it where the silence began: after 48 clocks, beat 2.
#[test]
fn a_continue_after_a_silence_starts_the_source_again() {
    let mut reader = playing(48);
    assert!(reader.on_timeout(at(60.0)).is_some());
    // Its clocks come back first, as from a source that sends them while stopped.
    feed(&mut reader, 96..120);
    let events = reader.receive(resume(), at(119.5));
    assert_eq!(
        events[..],
        [SourceEvent::Stop {
            at: at(119.5),
            position: None
        }]
    );
    assert_eq!(started(&reader.receive(clock(), at(120.0))), 2.0);
}

/// A message after a silence gives the loss first, then what it says.
#[test]
fn a_pointer_after_a_silence_moves_the_source() {
    let mut reader = playing(48);
    let events = reader.receive(pointer(64), at(96.0));
    assert!(matches!(
        events[..],
        [
            SourceEvent::Lost { .. },
            SourceEvent::Stop { .. },
            SourceEvent::Locate { .. }
        ]
    ));
    assert_eq!(reader.counts().ignored_pointers, 0);
    assert_eq!(reader.deadline(), None);
}

/// A Stop or a Start heard after a silence says what the source does again.
#[test]
fn a_start_after_a_silence_ends_the_doubt() {
    let mut reader = playing(48);
    reader.receive(start(), at(96.0));
    feed(&mut reader, 96..108);
    assert!(reader.receive(pointer(64), at(107.5)).is_empty());
    assert_eq!(reader.counts().ignored_pointers, 1);
}
