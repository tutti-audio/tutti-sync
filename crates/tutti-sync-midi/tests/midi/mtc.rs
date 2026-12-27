//! The time code reader, from constructed Quarter Frames and arrival times. The figures are
//! RP-004's: its example on p. 4, `F1 0X` on the boundary of the frame it states, and the
//! frame counts of its four types.

use tutti_sync_midi::MtcReader;
use tutti_sync_midi::tutti_midi1::U7;
use tutti_sync_midi::tutti_midi1::system::QuarterFrame;
use tutti_sync_midi::tutti_sync::tutti_ump::Instant;
use tutti_sync_midi::tutti_sync::{Position, Reading, SourceEvent};
use tutti_sync_midi::tutti_universal_sysex::mtc::{Labels, Rate, TimeCode};
use tutti_sync_midi::tutti_universal_sysex::sample_dump::{Handshake, HandshakeFlag};

/// A drop-frame frame: 30 labels a second less two a minute but every tenth, at 29.97.
const DROP: f64 = 1001.0 / 30_000.0;

pub(crate) fn labels(hours: u8, minutes: u8, seconds: u8, frames: u8) -> Labels {
    Labels {
        hours,
        minutes,
        seconds,
        frames,
    }
}

const MIDNIGHT: Labels = Labels {
    hours: 0,
    minutes: 0,
    seconds: 0,
    frames: 0,
};

fn code(rate: Rate, at: Labels) -> TimeCode {
    TimeCode::new(rate, at).unwrap()
}

fn instant(seconds: f64) -> Instant {
    Instant::from_micros((seconds * 1e6).round() as u64)
}

/// A reader and the input's clock: a Quarter Frame every `period` seconds.
struct Cable {
    reader: MtcReader,
    time: f64,
    period: f64,
}

impl Cable {
    fn new(period: f64) -> Self {
        Self {
            reader: MtcReader::new(MIDNIGHT),
            time: 1.0,
            period,
        }
    }

    fn piece(&mut self, piece: QuarterFrame) -> Vec<SourceEvent> {
        let events = self.reader.quarter_frame(piece, instant(self.time));
        self.time += self.period;
        events.to_vec()
    }

    /// The eight pieces of each cycle whose label is the frame count in `counts`.
    fn cycles(&mut self, rate: Rate, counts: &[u64]) -> Vec<SourceEvent> {
        counts
            .iter()
            .flat_map(|&count| {
                TimeCode::from_frame_count(count, rate)
                    .quarter_frames()
                    .frames()
            })
            .flat_map(|piece| self.piece(piece))
            .collect()
    }

    fn full(&mut self, time: TimeCode) -> Vec<SourceEvent> {
        let events = self.reader.full_message(time, instant(self.time)).to_vec();
        self.time += self.period;
        events
    }

    fn nak(&mut self, flag: HandshakeFlag) -> Vec<SourceEvent> {
        let handshake = Handshake {
            flag,
            packet: U7::new(5).unwrap(),
        };
        self.reader
            .handshake(handshake, instant(self.time))
            .to_vec()
    }
}

/// `count` cycles from the frame `first`, each two frames on.
fn advancing(first: u64, count: u64) -> Vec<u64> {
    (0..count).map(|n| first + 2 * n).collect()
}

fn seconds(position: Position) -> f64 {
    match position {
        Position::Time(time) => time.get(),
        Position::Song(beat) => panic!("a beat: {beat:?}"),
    }
}

fn starts(events: &[SourceEvent]) -> Vec<f64> {
    events
        .iter()
        .filter_map(|event| match *event {
            SourceEvent::Start { position, .. } => Some(seconds(position)),
            _ => None,
        })
        .collect()
}

fn stops(events: &[SourceEvent]) -> Vec<Option<f64>> {
    events
        .iter()
        .filter_map(|event| match *event {
            SourceEvent::Stop { position, .. } => Some(position.map(seconds)),
            _ => None,
        })
        .collect()
}

fn locates(events: &[SourceEvent]) -> Vec<f64> {
    events
        .iter()
        .filter_map(|event| match *event {
            SourceEvent::Locate { position } => Some(seconds(position)),
            _ => None,
        })
        .collect()
}

fn readings(events: &[SourceEvent]) -> Vec<(f64, f64)> {
    events
        .iter()
        .filter_map(|event| match *event {
            SourceEvent::Timing {
                reading: Reading::Time { time, speed },
                ..
            } => Some((time?.get(), speed?.get())),
            _ => None,
        })
        .collect()
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 2e-5
}

/// RP-004 p. 4: 01:37:52:16, 30 frames non-drop, is `F1 00`, `11`, `24`, `33`, `45`, `52`,
/// `61`, `76`. Its frame is 5872 s × 30 + 16 = 176176.
#[test]
fn the_example_of_the_specification_is_read() {
    let mut cable = Cable::new(1.0 / 120.0);
    let first = [0x00, 0x11, 0x24, 0x33, 0x45, 0x52, 0x61, 0x76];
    let second = [0x02, 0x11, 0x24, 0x33, 0x45, 0x52, 0x61, 0x76];
    let events: Vec<_> = first
        .into_iter()
        .chain(second)
        .flat_map(|data| cable.piece(QuarterFrame::from_data(U7::new(data).unwrap())))
        .collect();
    // The second cycle states frame 176178, and its last piece is seven quarter frames on.
    assert_eq!(starts(&events).len(), 1);
    assert!(close(starts(&events)[0], 176_179.75 / 30.0));
    assert_eq!(
        cable.reader.time_code(),
        Some(code(Rate::Fps30, labels(1, 37, 52, 19)))
    );
}

/// `F1 0X` is on the boundary of the frame it states, and each piece a quarter frame on: the
/// time "2 frames old" at `F1 7X` is, at the next `F1 0X`, two frames on exactly (p. 3).
#[test]
fn each_piece_states_its_quarter_of_a_frame() {
    for (rate, frame) in [
        (Rate::Fps24, 1.0 / 24.0),
        (Rate::Fps25, 1.0 / 25.0),
        (Rate::Fps30, 1.0 / 30.0),
        (Rate::Fps30DropFrame, DROP),
    ] {
        let mut cable = Cable::new(frame / 4.0);
        cable.cycles(rate, &advancing(1000, 3));
        for piece in 0..8 {
            let qf = TimeCode::from_frame_count(1006, rate)
                .quarter_frames()
                .frames()[piece];
            let events = cable.piece(qf);
            let (time, speed) = readings(&events)[0];
            assert!(
                close(time, (1006.0 + piece as f64 / 4.0) * frame),
                "{rate:?} {piece}: {time}"
            );
            assert!((speed - 1.0).abs() < 1e-3, "{rate:?} {speed}");
        }
    }
}

#[test]
fn two_agreeing_cycles_start_it_and_no_fewer() {
    let mut cable = Cable::new(1.0 / 100.0);
    assert_eq!(cable.cycles(Rate::Fps25, &[100]), []);
    assert_eq!(cable.reader.deadline(), None);
    let events = cable.cycles(Rate::Fps25, &[102]);
    assert_eq!(starts(&events).len(), 1);
    assert!(matches!(events[0], SourceEvent::Start { .. }));
    assert!(matches!(events[1], SourceEvent::Timing { .. }));
    assert_eq!(events.len(), 2);
}

/// Cycles that disagree do not start it.
#[test]
fn cycles_that_disagree_do_not_start_it() {
    let mut cable = Cable::new(1.0 / 100.0);
    assert_eq!(cable.cycles(Rate::Fps25, &[100, 200, 300, 400]), []);
}

/// A drop-frame day has 2 589 408 frames, so a label two frames short of midnight is two
/// before the origin, and one past noon is before it too.
#[test]
fn a_drop_frame_day_is_2_589_408_frames() {
    let rate = Rate::Fps30DropFrame;
    let day = 2_589_408;
    let mut cable = Cable::new(DROP / 4.0);
    let events = cable.cycles(rate, &[day - 4, day - 2]);
    assert!(close(starts(&events)[0], (-2.0 + 1.75) * DROP));

    let mut cable = Cable::new(DROP / 4.0);
    let events = cable.cycles(rate, &[day / 2 + 2, day / 2 + 4]);
    let start = starts(&events)[0];
    assert!(
        close(start, (-(day as f64) / 2.0 + 4.0 + 1.75) * DROP),
        "{start}"
    );
}

/// Drop-frame labels are counted: 00:01:00:02 is the frame after 00:00:59:29, the 1800th.
#[test]
fn drop_frame_labels_are_counted() {
    let rate = Rate::Fps30DropFrame;
    let mut cable = Cable::new(DROP / 4.0);
    cable.cycles(rate, &[1796, 1798]);
    let events = cable.cycles(rate, &[1800]);
    assert_eq!(
        TimeCode::from_frame_count(1800, rate),
        code(rate, labels(0, 1, 0, 2))
    );
    assert!(stops(&events).is_empty() && starts(&events).is_empty());
    let (time, _) = readings(&events)[7];
    assert!(close(time, 1801.75 * DROP), "{time}");
}

#[test]
fn time_is_counted_from_the_origin() {
    let mut cable = Cable::new(1.0 / 100.0);
    cable.reader.set_origin(labels(1, 0, 0, 0));
    // 01:00:10:00 is 90250 frames at 25.
    let events = cable.cycles(Rate::Fps25, &[90_248, 90_250]);
    assert!(close(starts(&events)[0], 10.0 + 1.75 / 25.0));

    // A frame number 24 fps does not reach is counted on: 29 is 5 into the next second.
    let mut cable = Cable::new(1.0 / 96.0);
    cable.reader.set_origin(labels(0, 0, 0, 29));
    let events = cable.cycles(Rate::Fps24, &[46, 48]);
    assert!(close(starts(&events)[0], (48.0 - 29.0 + 1.75) / 24.0));
}

/// Type 3 labels at 29.97, as some send them: the speed reads 1000/1001, and the time is the
/// labels'.
#[test]
fn non_drop_labels_at_29_97_read_a_thousandth_slow() {
    let mut cable = Cable::new(1001.0 / 120_000.0);
    let events = cable.cycles(Rate::Fps30, &advancing(300, 60));
    let (time, speed) = *readings(&events).last().unwrap();
    assert!((speed - 1000.0 / 1001.0).abs() < 1e-4, "{speed}");
    assert!(close(time, (300.0 + 118.0 + 1.75) / 30.0), "{time}");
}

#[test]
fn a_full_message_locates_and_one_cycle_after_it_starts() {
    let rate = Rate::Fps25;
    let mut cable = Cable::new(1.0 / 100.0);
    let events = cable.full(code(rate, labels(0, 0, 4, 0)));
    assert_eq!(locates(&events).len(), 1);
    assert!(close(locates(&events)[0], 4.0));
    assert_eq!(events.len(), 1);
    assert_eq!(
        cable.reader.time_code(),
        Some(code(rate, labels(0, 0, 4, 0)))
    );
    let events = cable.cycles(rate, &[100]);
    assert_eq!(starts(&events).len(), 1);
}

/// Shuttling, as p. 3 and p. 5 describe it: Full Messages, each a locate and none a start.
#[test]
fn a_shuttle_only_locates() {
    let rate = Rate::Fps30;
    let mut cable = Cable::new(1.0 / 120.0);
    for seconds in [9, 6, 3] {
        let events = cable.full(code(rate, labels(0, 0, seconds, 0)));
        assert!(close(locates(&events)[0], f64::from(seconds)));
        assert_eq!(events.len(), 1);
    }
}

#[test]
fn a_full_message_while_running_says_nothing_or_moves_it() {
    let rate = Rate::Fps25;
    let mut cable = Cable::new(1.0 / 100.0);
    cable.cycles(rate, &advancing(100, 4));
    // It is at frame 108 now, a piece after 107.75.
    let here = cable.full(TimeCode::from_frame_count(108, rate));
    assert_eq!(here, []);
    assert_eq!(cable.reader.counts().ignored_full_messages, 1);
    cable.cycles(rate, &advancing(108, 2));
    let events = cable.full(TimeCode::from_frame_count(2500, rate));
    assert_eq!(stops(&events).len(), 1);
    assert!(close(stops(&events)[0].unwrap(), 112.0 / 25.0));
    assert!(close(locates(&events)[0], 100.0));
}

#[test]
fn a_silence_loses_it_and_a_return_that_went_on_only_reads() {
    let rate = Rate::Fps25;
    let mut cable = Cable::new(1.0 / 100.0);
    cable.cycles(rate, &advancing(100, 4));
    let last = cable.time - 0.01;
    // Four periods are 40 ms: the least silence, 50 ms, is longer.
    assert_eq!(cable.reader.deadline(), Some(instant(last + 0.05)));
    assert_eq!(cable.reader.on_timeout(instant(last + 0.049)), None);
    let lost = cable.reader.on_timeout(instant(last + 0.05));
    assert_eq!(
        lost,
        Some(SourceEvent::Lost {
            at: instant(last + 0.05)
        })
    );
    assert_eq!(cable.reader.deadline(), None);
    // It went on unheard for 24 frames, and is heard again where that takes it.
    cable.time = last + 0.01 + 24.0 / 25.0;
    let events = cable.cycles(rate, &advancing(132, 3));
    assert!(starts(&events).is_empty(), "{events:?}");
    assert!(stops(&events).is_empty());
    assert!(!readings(&events).is_empty());
}

#[test]
fn a_return_elsewhere_starts_again() {
    let rate = Rate::Fps25;
    let mut cable = Cable::new(1.0 / 100.0);
    cable.cycles(rate, &advancing(100, 4));
    cable.time += 0.5;
    let events = cable.cycles(rate, &advancing(2000, 2));
    assert!(matches!(events[0], SourceEvent::Lost { .. }));
    assert_eq!(starts(&events).len(), 1);
    assert!(close(starts(&events)[0], (2000.0 + 1.75) / 25.0));
}

#[test]
fn a_nak_stops_a_running_source() {
    let rate = Rate::Fps25;
    let mut cable = Cable::new(1.0 / 100.0);
    assert_eq!(cable.nak(HandshakeFlag::Nak), []);
    cable.cycles(rate, &advancing(100, 3));
    assert_eq!(cable.nak(HandshakeFlag::Ack), []);
    let events = cable.nak(HandshakeFlag::Nak);
    assert!(close(stops(&events)[0].unwrap(), 105.75 / 25.0));
    assert_eq!(cable.nak(HandshakeFlag::Nak), []);
    assert_eq!(cable.reader.deadline(), None);
}

/// The same frame twice over after its first is two cycles with no advance.
#[test]
fn two_cycles_with_no_advance_stop_it_where_they_state() {
    let rate = Rate::Fps25;
    let mut cable = Cable::new(1.0 / 100.0);
    cable.cycles(rate, &advancing(100, 3));
    let once = cable.cycles(rate, &[104]);
    assert!(stops(&once).is_empty());
    let twice = cable.cycles(rate, &[104]);
    assert_eq!(stops(&twice).len(), 1);
    assert!(close(stops(&twice)[0].unwrap(), 104.0 / 25.0));
    assert_eq!(cable.cycles(rate, &[104, 104]), []);
    let events = cable.cycles(rate, &[106]);
    assert_eq!(starts(&events).len(), 1);
}

/// A source that stands when first heard is located, not started.
#[test]
fn a_standing_source_is_located() {
    let rate = Rate::Fps25;
    let mut cable = Cable::new(1.0 / 100.0);
    let events = cable.cycles(rate, &[100, 100, 100]);
    assert_eq!(events.len(), 1);
    assert!(close(locates(&events)[0], 4.0));
}

/// One cycle that jumps is dropped; two that agree with each other are a move.
#[test]
fn a_move_is_taken_from_two_cycles() {
    let rate = Rate::Fps25;
    let mut cable = Cable::new(1.0 / 100.0);
    cable.cycles(rate, &advancing(100, 3));
    let stray = cable.cycles(rate, &[900, 108]);
    assert!(starts(&stray).is_empty() && stops(&stray).is_empty());
    assert_eq!(cable.reader.counts().discarded_cycles, 1);
    let (time, _) = *readings(&stray).last().unwrap();
    assert!(close(time, 109.75 / 25.0), "{time}");

    let moved = cable.cycles(rate, &advancing(700, 2));
    assert_eq!(starts(&moved).len(), 1);
    assert!(close(starts(&moved)[0], 703.75 / 25.0));
    assert_eq!(cable.reader.counts().discarded_cycles, 1);
}

/// A piece that does not arrive costs its cycle and no time.
#[test]
fn a_missing_piece_drops_its_cycle_only() {
    let rate = Rate::Fps25;
    let mut cable = Cable::new(1.0 / 100.0);
    cable.cycles(rate, &advancing(100, 3));
    let pieces = TimeCode::from_frame_count(106, rate)
        .quarter_frames()
        .frames();
    for (number, piece) in pieces.into_iter().enumerate() {
        if number == 3 {
            cable.time += 0.01;
            continue;
        }
        let events = cable.piece(piece);
        let (time, speed) = readings(&events)[0];
        assert!(
            close(time, (106.0 + number as f64 / 4.0) / 25.0),
            "{number}: {time}"
        );
        assert!((speed - 1.0).abs() < 1e-3);
    }
    let events = cable.cycles(rate, &[108]);
    assert!(starts(&events).is_empty() && stops(&events).is_empty());
    let counts = cable.reader.counts();
    assert_eq!((counts.discarded_cycles, counts.ticks.missed), (1, 1));
}

/// One piece a step back is not reverse, and costs nothing.
#[test]
fn one_piece_out_of_place_is_passed_over() {
    let rate = Rate::Fps25;
    let mut cable = Cable::new(1.0 / 100.0);
    cable.cycles(rate, &advancing(100, 3));
    let pieces = TimeCode::from_frame_count(106, rate)
        .quarter_frames()
        .frames();
    let mut events = Vec::new();
    for piece in &pieces[..4] {
        events.extend(cable.piece(*piece));
    }
    cable.time -= 0.005;
    assert_eq!(cable.piece(pieces[2]), []);
    cable.time -= 0.005;
    for piece in &pieces[4..] {
        events.extend(cable.piece(*piece));
    }
    events.extend(cable.cycles(rate, &[108]));
    assert!(!cable.reader.reversed());
    assert!(starts(&events).is_empty() && stops(&events).is_empty());
    let (time, _) = *readings(&events).last().unwrap();
    assert!(close(time, 109.75 / 25.0), "{time}");
    let counts = cable.reader.counts();
    assert_eq!((counts.discarded_cycles, counts.ticks.missed), (0, 0));
}

/// Silent, then cued: a transport that freewheels is stopped, and located.
#[test]
fn a_full_message_after_a_silence_stops_and_locates() {
    let rate = Rate::Fps25;
    let mut cable = Cable::new(1.0 / 100.0);
    cable.cycles(rate, &advancing(100, 3));
    cable.time += 0.5;
    let events = cable.full(TimeCode::from_frame_count(2500, rate));
    assert!(matches!(events[0], SourceEvent::Lost { .. }));
    assert_eq!(stops(&events), [None]);
    assert!(close(locates(&events)[0], 100.0));
    assert_eq!(events.len(), 3);
}

/// Frame 0 of minute 1 is a label drop-frame does not have.
#[test]
fn a_label_drop_frame_skips_is_dropped() {
    let rate = Rate::Fps30DropFrame;
    let mut cable = Cable::new(DROP / 4.0);
    cable.cycles(rate, &advancing(1794, 2));
    let skipped = [0x00, 0x10, 0x20, 0x30, 0x41, 0x50, 0x60, 0x74];
    for data in skipped {
        cable.piece(QuarterFrame::from_data(U7::new(data).unwrap()));
    }
    assert_eq!(cable.reader.counts().discarded_cycles, 1);
}

/// p. 3: in reverse the pieces come from `F1 7X` to `F1 0X`, and `F1 0X` is on the boundary of
/// the frame it states.
#[test]
fn reverse_stops_it_and_locates() {
    let rate = Rate::Fps25;
    let mut cable = Cable::new(1.0 / 100.0);
    cable.cycles(rate, &advancing(100, 3));
    let mut events = Vec::new();
    for count in [104, 102, 100] {
        let pieces = TimeCode::from_frame_count(count, rate)
            .quarter_frames()
            .frames();
        for piece in pieces.into_iter().rev() {
            events.extend(cable.piece(piece));
        }
    }
    assert!(cable.reader.reversed());
    assert_eq!(stops(&events).len(), 1);
    assert!(close(stops(&events)[0].unwrap(), 105.75 / 25.0));
    assert_eq!(locates(&events), [102.0 / 25.0, 100.0 / 25.0]);
    assert!(starts(&events).is_empty());

    let events = cable.cycles(rate, &advancing(100, 3));
    assert!(!cable.reader.reversed());
    assert_eq!(starts(&events).len(), 1);
}

/// RP-004 p. 4: from VITC a cycle may advance by one frame or not at all. A source at three
/// quarters of speed goes 2, 1, 2, 2, 0, 2.
#[test]
fn vitc_steps_read_as_their_mean_advance() {
    let rate = Rate::Fps30;
    // The frames come at the rate's spacing; it is the labels that fall behind.
    let mut cable = Cable::new(1.0 / 120.0);
    let mut label = 1000;
    let counts: Vec<u64> = [2, 1, 2, 2, 0, 2]
        .into_iter()
        .cycle()
        .take(96)
        .map(|step| {
            let now = label;
            label += step;
            now
        })
        .collect();
    let events = cable.cycles(rate, &counts);
    assert_eq!(starts(&events).len(), 1);
    assert!(stops(&events).is_empty(), "{events:?}");
    // The labels less a line of 1.5 frames a cycle are 0, ½, 0, ½, 1, −½: a quarter frame
    // ahead on average, which is where the source is read, to a hundredth of a frame.
    let all = readings(&events);
    for (number, &(time, speed)) in all.iter().enumerate().skip(all.len() - 48) {
        // The first reading is the sixteenth piece's, two cycles in.
        let piece = number + 15;
        let frames = 1000.25 + 0.75 * piece as f64 / 4.0;
        assert!(
            (time * 30.0 - frames).abs() < 0.01,
            "{piece}: {}",
            time * 30.0 - frames
        );
        assert!((speed - 0.75).abs() < 0.001, "{speed}");
    }
    assert_eq!(cable.reader.counts().discarded_cycles, 0);
}

/// However irregular the Quarter Frames come, the source starts before it says where it is.
#[test]
fn uneven_quarter_frames_start_before_they_give_a_time() {
    let mut number: u64 = 0x2545_f491_4f6c_dd1d;
    let mut below = |bound: u64| {
        number ^= number << 13;
        number ^= number >> 7;
        number ^= number << 17;
        number % bound
    };
    let mut started = 0;
    for case in 0..500 {
        let mut reader = MtcReader::new(labels(0, 0, 0, 0));
        let (mut micros, mut playing) = (0, false);
        // After a jump one cycle is enough to start.
        let time = TimeCode::from_frame_count(0, Rate::Fps25);
        reader.full_message(time, Instant::from_micros(0));
        for n in 0..64 {
            let cycle = TimeCode::from_frame_count(2 * (n / 8), Rate::Fps25).quarter_frames();
            // Pieces that come in bunches, as over a network.
            micros += [100, 10_000, 45_000][below(3) as usize] + below(2_000);
            let at = Instant::from_micros(micros);
            let events = reader.quarter_frame(cycle.frames()[(n % 8) as usize], at);
            for event in events {
                match event {
                    SourceEvent::Start { .. } => {
                        started += 1;
                        playing = true;
                    }
                    SourceEvent::Stop { .. } => playing = false,
                    SourceEvent::Timing { .. } => assert!(playing, "case {case}, piece {n}"),
                    _ => {}
                }
            }
        }
    }
    assert!(started > 100, "{started}");
}
