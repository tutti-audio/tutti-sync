//! A source read off the packets of an input.

use tutti_sync_midi::PacketReader;
use tutti_sync_midi::tutti_midi1::system::{Common, Message as System, RealTime};
use tutti_sync_midi::tutti_midi1::{U7, U14};
use tutti_sync_midi::tutti_sync::tutti_units::{Beat, Seconds};
use tutti_sync_midi::tutti_sync::{Position, Reading, SourceEvent};
use tutti_sync_midi::tutti_ump::sysex7::{Packets, Payload};
use tutti_sync_midi::tutti_ump::{Group, Instant, Message, Ump};
use tutti_sync_midi::tutti_universal_sysex::mtc::{self, Rate, TimeCode};
use tutti_sync_midi::tutti_universal_sysex::sample_dump::{self, Handshake, HandshakeFlag};
use tutti_sync_midi::tutti_universal_sysex::universal::{NonRealTime, RealTime as Universally};
use tutti_sync_midi::tutti_universal_sysex::{Addressed, DeviceId, Recipient, Universal};

use crate::mtc::labels;

fn group(number: u8) -> Group {
    Group::new(number).unwrap()
}

fn at(millis: u64) -> Instant {
    Instant::from_micros(millis * 1_000)
}

fn system(on: Group, message: System) -> Ump {
    Ump::from(Message::System(on, message))
}

fn clock(on: Group) -> Ump {
    system(on, System::RealTime(RealTime::TimingClock))
}

fn start(on: Group) -> Ump {
    system(on, System::RealTime(RealTime::Start))
}

/// The packets that send `message` on `on`, to all devices.
pub(crate) fn sysex(on: Group, message: Universal) -> Vec<Ump> {
    sysex_to(Recipient::AllCall, on, message)
}

fn sysex_to(device_id: Recipient, on: Group, message: Universal) -> Vec<Ump> {
    let addressed = Addressed { device_id, message };
    let written = addressed.payload();
    let payload: Vec<u8> = written.as_slice().iter().map(|byte| byte.get()).collect();
    let payload = Payload::try_from(payload.as_slice()).unwrap();
    Packets::from_payload(on, payload).collect()
}

fn full_message(on: Group) -> Vec<Ump> {
    let time = TimeCode::new(Rate::Fps25, labels(0, 0, 5, 0)).unwrap();
    let message = mtc::Message::FullMessage(time);
    sysex(on, Universal::RealTime(Universally::MidiTimeCode(message)))
}

fn handshake(on: Group, flag: HandshakeFlag) -> Vec<Ump> {
    let handshake = Handshake {
        flag,
        packet: U7::new(0).unwrap(),
    };
    let message = sample_dump::Message::Handshake(handshake);
    sysex(on, Universal::NonRealTime(NonRealTime::SampleDump(message)))
}

/// Two clocks on two groups: only the one that spoke first is read, so its tempo is what the
/// reader says, not one mixed from both.
#[test]
fn one_group_is_read() {
    let mut reader = PacketReader::midi_clock();
    reader.receive(start(group(0)), at(0));
    reader.receive(start(group(1)), at(0));
    let mut tempo = None;
    for tick in 0..96 {
        // 125 bpm on group 0: 20 ms a clock; group 1 is three times as fast.
        for event in reader.receive(clock(group(0)), at(tick * 20)) {
            if let SourceEvent::Timing {
                reading: Reading::Song { tempo: read, .. },
                ..
            } = event
            {
                tempo = read;
            }
        }
        for offset in [3, 9, 15] {
            assert!(
                reader
                    .receive(clock(group(1)), at(tick * 20 + offset))
                    .is_empty()
            );
        }
    }
    let tempo = tempo.unwrap().get();
    assert!((tempo - 125.0).abs() < 0.01, "{tempo}");
}

/// A note, Active Sensing and a Tune Request are nothing the reader uses, so they claim no group.
#[test]
fn what_is_not_used_claims_no_group() {
    let mut reader = PacketReader::midi_clock();
    for message in [
        System::RealTime(RealTime::ActiveSensing),
        System::Common(Common::TuneRequest),
    ] {
        reader.receive(system(group(2), message), at(0));
    }
    reader.receive(Ump::masked([0x2290_3C40, 0, 0, 0]), at(0));
    assert_eq!(reader.group(), None);
    // What a stopped source says comes out, and chooses no group.
    let pointer = System::Common(Common::SongPositionPointer(U14::new(4).unwrap()));
    assert!(!reader.receive(system(group(3), pointer), at(1)).is_empty());
    assert_eq!(reader.group(), None);
    reader.receive(clock(group(3)), at(2));
    assert_eq!(reader.group(), Some(group(3)));
}

#[test]
fn a_full_message_is_joined_and_chooses_no_group() {
    let mut reader = PacketReader::time_code(labels(0, 0, 0, 0));
    // A message of another group comes in between the packets.
    let (mine, other) = (
        full_message(group(1)),
        handshake(group(2), HandshakeFlag::Ack),
    );
    assert!(mine.len() > 1);
    let mut events = Vec::new();
    for (index, &packet) in mine.iter().enumerate() {
        events.extend(reader.receive(packet, at(index as u64)));
        for &packet in &other {
            events.extend(reader.receive(packet, at(index as u64)));
        }
    }
    assert_eq!(
        events,
        [SourceEvent::Locate {
            position: Position::Time(Seconds::new(5.0))
        }]
    );
    assert_eq!(reader.group(), None);
}

#[test]
fn a_nak_on_another_group_stops_nothing() {
    let mut reader = PacketReader::time_code(labels(0, 0, 0, 0));
    let pieces = |count| {
        TimeCode::from_frame_count(count, Rate::Fps25)
            .quarter_frames()
            .frames()
    };
    let mut micros = 0;
    for count in [100, 102, 104] {
        for piece in pieces(count) {
            micros += 10_000;
            let message = System::Common(Common::QuarterFrame(piece));
            reader.receive(system(group(0), message), Instant::from_micros(micros));
        }
    }
    let now = Instant::from_micros(micros + 1_000);
    let stops = |events: &[SourceEvent]| {
        events
            .iter()
            .any(|event| matches!(event, SourceEvent::Stop { .. }))
    };
    for packet in handshake(group(1), HandshakeFlag::Nak) {
        assert!(reader.receive(packet, now).is_empty());
    }
    let events: Vec<_> = handshake(group(0), HandshakeFlag::Nak)
        .into_iter()
        .flat_map(|packet| reader.receive(packet, now))
        .collect();
    assert!(stops(&events), "{events:?}");
}

#[test]
fn a_silence_is_reported_at_the_deadline() {
    let mut reader = PacketReader::midi_clock();
    reader.receive(start(group(0)), at(0));
    for tick in 0..48 {
        reader.receive(clock(group(0)), at(tick * 20));
    }
    let deadline = reader.deadline().unwrap();
    let after = Instant::from_micros(deadline.as_micros() + 1);
    assert_eq!(
        reader.on_timeout(after),
        Some(SourceEvent::Lost { at: deadline })
    );
}

/// A port closed after its source's silence had lasted too long loses it when that happened, not
/// when the port closed. Four periods of 20 ms are under the least silence of 100 ms after the
/// last clock at 950 ms, and four of 10 ms under the least of 50 ms after the last Quarter Frame.
#[test]
fn a_port_that_closes_late_loses_the_source_at_its_deadline() {
    let mut reader = playing();
    assert_eq!(
        reader.on_close(at(5_000)),
        Some(SourceEvent::Lost { at: at(1_050) })
    );

    let mut reader = PacketReader::time_code(labels(0, 0, 0, 0));
    for piece in 0..16u64 {
        let set = TimeCode::from_frame_count(2 * (piece / 8), Rate::Fps25);
        let frame = set.quarter_frames().frames()[(piece % 8) as usize];
        let message = System::Common(Common::QuarterFrame(frame));
        reader.receive(system(group(0), message), at(piece * 10));
    }
    assert_eq!(
        reader.on_close(at(5_000)),
        Some(SourceEvent::Lost { at: at(200) })
    );
}

/// The events of the clocks of `on`, 20 ms apart from `from` on.
fn clocks(reader: &mut PacketReader, on: Group, from: u64) -> Vec<SourceEvent> {
    (0..48)
        .flat_map(|tick| reader.receive(clock(on), at(from + tick * 20)))
        .collect()
}

/// The position of the Start among `events`.
fn start_position(events: &[SourceEvent]) -> Option<Position> {
    events.iter().find_map(|event| match event {
        SourceEvent::Start { position, .. } => Some(*position),
        _ => None,
    })
}

fn beats(beat: f64) -> Option<Position> {
    Some(Position::Song(Beat::new(beat)))
}

/// A pointer of one group is where its Continue starts, whatever others send meanwhile.
#[test]
fn a_pointer_is_not_disturbed_by_another_group() {
    let mut reader = PacketReader::midi_clock();
    // Eight MIDI beats are two quarter notes.
    let pointer = System::Common(Common::SongPositionPointer(U14::new(8).unwrap()));
    reader.receive(system(group(0), pointer), at(0));
    for message in [RealTime::Stop, RealTime::Reset, RealTime::Start] {
        reader.receive(system(group(1), System::RealTime(message)), at(1));
    }
    let proceed = system(group(0), System::RealTime(RealTime::Continue));
    reader.receive(proceed, at(2));
    let events = clocks(&mut reader, group(0), 10);
    assert_eq!(start_position(&events), beats(2.0));
    assert_eq!(reader.group(), Some(group(0)));
}

#[test]
fn a_stray_stop_between_a_start_and_its_clock_changes_nothing() {
    let mut reader = PacketReader::midi_clock();
    reader.receive(start(group(0)), at(0));
    reader.receive(system(group(1), System::RealTime(RealTime::Stop)), at(1));
    let events = clocks(&mut reader, group(0), 10);
    assert_eq!(start_position(&events), beats(0.0));
}

/// A Start with no clocks behind it starts nothing on another group.
#[test]
fn a_stray_start_starts_nothing_on_another_group() {
    let mut reader = PacketReader::midi_clock();
    reader.receive(start(group(1)), at(0));
    assert_eq!(reader.group(), None);
    let events = clocks(&mut reader, group(0), 10);
    assert_eq!(reader.group(), Some(group(0)));
    assert_eq!(start_position(&events), None);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, SourceEvent::Timing { locked: true, .. }))
    );
    assert!(reader.deadline().is_none());
}

/// A reader whose group 0 plays, its last clock at 950 ms.
fn playing() -> PacketReader {
    let mut reader = PacketReader::midi_clock();
    reader.receive(start(group(0)), at(0));
    clocks(&mut reader, group(0), 10);
    reader
}

#[test]
fn a_port_that_closes_loses_a_running_source_once() {
    let mut reader = playing();
    assert_eq!(
        reader.on_close(at(960)),
        Some(SourceEvent::Lost { at: at(960) })
    );
    assert_eq!((reader.group(), reader.deadline()), (None, None));
    assert_eq!(reader.on_close(at(970)), None);
    assert_eq!(PacketReader::midi_clock().on_close(at(0)), None);
    let mut stopped = playing();
    stopped.receive(system(group(0), System::RealTime(RealTime::Stop)), at(960));
    assert_eq!(stopped.on_close(at(970)), None);
}

/// After a port closed, a device on the same group or another is read from the start.
#[test]
fn a_device_after_a_closed_port_is_read_anew() {
    for (number, from) in [(0, 961), (1, 961), (0, 10_000), (1, 10_000)] {
        let mut reader = playing();
        reader.on_close(at(960));
        reader.receive(start(group(number)), at(from));
        let events = clocks(&mut reader, group(number), from + 1);
        assert_eq!(start_position(&events), beats(0.0), "{number} {from}");
        assert_eq!(reader.group(), Some(group(number)));
    }
}

/// A chosen device that stops cleanly gives way after 2 s of silence, and not before.
#[test]
fn a_stopped_device_gives_way_after_two_seconds() {
    let mut reader = playing();
    reader.receive(
        system(group(0), System::RealTime(RealTime::Stop)),
        at(1_000),
    );
    assert!(reader.receive(clock(group(1)), at(2_999)).is_empty());
    assert_eq!(reader.group(), Some(group(0)));
    assert!(!reader.receive(clock(group(1)), at(3_000)).is_empty());
    assert_eq!(reader.group(), Some(group(1)));
    assert!(reader.receive(clock(group(0)), at(3_001)).is_empty());
}

/// A chosen device that falls silent is reported lost before the one that takes over is read,
/// whether or not the caller had asked.
#[test]
fn a_silent_device_is_lost_before_another_takes_over() {
    for asked in [false, true] {
        let mut reader = playing();
        let deadline = reader.deadline().unwrap();
        let mut is_reported = false;
        // The other has been playing all along, unheard.
        reader.receive(start(group(1)), at(20));
        for tick in 0..147 {
            let now = at(25 + tick * 20);
            if asked && !is_reported && now > deadline {
                is_reported = reader.on_timeout(now).is_some();
                assert!(is_reported);
            }
            assert!(reader.receive(clock(group(1)), now).is_empty());
        }
        let events = reader.receive(clock(group(1)), at(2_965));
        assert_eq!(reader.group(), Some(group(1)), "{events:?}");
        let lost = SourceEvent::Lost { at: deadline };
        assert_eq!(events.first() == Some(&lost), !asked, "{events:?}");
        // It starts where it is by now, on its 148th clock.
        assert_eq!(start_position(&events), beats(147.0 / 24.0), "{events:?}");
        let next = reader.receive(clock(group(1)), at(2_985));
        assert_eq!(start_position(&next), None, "{next:?}");
    }
}

/// Clocks of a stopped device take over without a start, and its own start then counts.
#[test]
fn a_stopped_device_that_takes_over_starts_when_it_says_so() {
    let mut reader = playing();
    let events = reader.receive(clock(group(1)), at(3_000));
    assert_eq!(reader.group(), Some(group(1)));
    assert_eq!(start_position(&events), None, "{events:?}");
    reader.receive(start(group(1)), at(3_010));
    let events = reader.receive(clock(group(1)), at(3_020));
    assert_eq!(start_position(&events), beats(0.0), "{events:?}");
}

/// The loss of the device that was comes before the Start of the other.
#[test]
fn a_takeover_can_give_three_events() {
    let mut reader = playing();
    reader.receive(start(group(1)), at(20));
    let events = reader.receive(clock(group(1)), at(3_000));
    assert!(
        matches!(
            events.as_slice(),
            [
                SourceEvent::Lost { .. },
                SourceEvent::Start { .. },
                SourceEvent::Timing { .. }
            ]
        ),
        "{events:?}"
    );
}

/// Time code that was running unheard says where it is only every eighth piece, so its start
/// comes some packets after it took over, once.
#[test]
fn running_time_code_that_takes_over_starts_where_it_is() {
    let mut reader = PacketReader::time_code(labels(0, 0, 0, 0));
    let piece = |on, n: u64| {
        let cycle = TimeCode::from_frame_count(2 * (n / 8), Rate::Fps25).quarter_frames();
        system(
            on,
            System::Common(Common::QuarterFrame(cycle.frames()[(n % 8) as usize])),
        )
    };
    // Four pieces to a frame of 40 ms.
    let mut starts = Vec::new();
    for n in 0..80 {
        reader.receive(piece(group(0), n), at(n * 10));
        assert!(reader.receive(piece(group(1), n), at(n * 10)).is_empty());
    }
    for n in 80..400 {
        let events = reader.receive(piece(group(1), n), at(n * 10));
        starts.extend(events.into_iter().filter_map(|event| match event {
            SourceEvent::Start { at, position } => Some((at, position)),
            _ => None,
        }));
    }
    assert_eq!(reader.group(), Some(group(1)));
    let [(at, Position::Time(time))] = starts.as_slice() else {
        panic!("{starts:?}");
    };
    let seconds = at.as_micros() as f64 / 1e6;
    assert!(seconds > 2.7, "{seconds}");
    assert!(
        (time.get() - seconds).abs() < 0.001,
        "{time:?} at {seconds}"
    );
}

/// A device that stopped unheard, and then only sends clocks, does not play when it takes over.
#[test]
fn a_device_that_stopped_unheard_starts_nothing_when_it_takes_over() {
    let mut reader = playing();
    reader.receive(start(group(1)), at(20));
    clocks(&mut reader, group(1), 25);
    // It was unplugged, and comes back standing.
    let events = clocks(&mut reader, group(1), 9_000);
    assert_eq!(reader.group(), Some(group(1)));
    assert_eq!(start_position(&events), None, "{events:?}");
    // Nor does the first one when it comes back in turn.
    let events = clocks(&mut reader, group(0), 20_000);
    assert_eq!(reader.group(), Some(group(0)));
    assert_eq!(start_position(&events), None, "{events:?}");
}

/// A keyboard that sends clocks all the time does not keep out the drum machine that is played.
#[test]
fn a_device_that_starts_takes_over_from_one_that_stands() {
    let mut reader = PacketReader::midi_clock();
    for tick in 0..100 {
        reader.receive(clock(group(1)), at(tick * 20));
    }
    assert_eq!(reader.group(), Some(group(1)));
    reader.receive(start(group(0)), at(2_000));
    let events = reader.receive(clock(group(0)), at(2_001));
    assert_eq!(reader.group(), Some(group(0)));
    assert_eq!(start_position(&events), beats(0.0), "{events:?}");
    // The keyboard keeps sending, and changes nothing.
    assert!(reader.receive(clock(group(1)), at(2_005)).is_empty());
    assert_eq!(reader.group(), Some(group(0)));
}

/// When the chosen device stops, another that plays on does not make the song jump to it.
#[test]
fn a_device_that_plays_on_does_not_take_over_when_the_chosen_one_stops() {
    let mut reader = playing();
    reader.receive(start(group(1)), at(20));
    clocks(&mut reader, group(1), 25);
    reader.receive(system(group(0), System::RealTime(RealTime::Stop)), at(990));
    for tick in 0..50 {
        reader.receive(clock(group(0)), at(1_000 + tick * 20));
        assert!(
            reader
                .receive(clock(group(1)), at(1_005 + tick * 20))
                .is_empty()
        );
    }
    assert_eq!(reader.group(), Some(group(0)));
}

/// The chosen device was unplugged while it played and comes back standing. It does not keep out
/// the one that is played next.
#[test]
fn a_device_that_came_back_after_its_loss_keeps_none_out() {
    let mut reader = playing();
    let deadline = reader.deadline().unwrap();
    let after = Instant::from_micros(deadline.as_micros() + 1);
    assert!(matches!(
        reader.on_timeout(after),
        Some(SourceEvent::Lost { .. })
    ));
    clocks(&mut reader, group(0), 5_000);
    reader.receive(start(group(1)), at(8_000));
    let events = reader.receive(clock(group(1)), at(8_001));
    assert_eq!(reader.group(), Some(group(1)));
    assert_eq!(start_position(&events), beats(0.0), "{events:?}");
}

/// A device whose Stop was not heard goes on from its place, though another was followed.
#[test]
fn a_device_continues_from_its_place_when_it_takes_over() {
    let mut reader = PacketReader::midi_clock();
    for tick in 0..10 {
        reader.receive(clock(group(0)), at(tick * 20));
    }
    reader.receive(start(group(1)), at(200));
    reader.receive(clock(group(1)), at(200));
    reader.receive(system(group(1), System::RealTime(RealTime::Stop)), at(210));
    reader.receive(start(group(0)), at(220));
    reader.receive(clock(group(0)), at(220));
    assert_eq!(reader.group(), Some(group(0)));
    // 48 clocks of a new start on group 1, unheard as group 0 plays, and then silence.
    reader.receive(start(group(1)), at(225));
    for tick in 0..48 {
        reader.receive(clock(group(0)), at(240 + tick * 20));
        reader.receive(clock(group(1)), at(245 + tick * 20));
    }
    reader.receive(
        system(group(0), System::RealTime(RealTime::Stop)),
        at(1_300),
    );
    reader.receive(
        system(group(1), System::RealTime(RealTime::Continue)),
        at(5_000),
    );
    let events = reader.receive(clock(group(1)), at(5_020));
    assert_eq!(reader.group(), Some(group(1)));
    assert_eq!(start_position(&events), beats(2.0), "{events:?}");
}

fn has_a_place(events: &[SourceEvent]) -> bool {
    events.iter().any(|event| {
        matches!(event, SourceEvent::Timing { reading: Reading::Song { beat, .. }, .. } if beat.is_some())
    })
}

/// One that was unplugged while it played comes back standing, after the chosen one stopped. Its
/// clocks have no place in the song, as a follower would play from there.
#[test]
fn a_device_that_stopped_unheard_gives_no_place_when_it_takes_over() {
    let mut reader = playing();
    reader.receive(start(group(1)), at(20));
    clocks(&mut reader, group(1), 25);
    reader.receive(system(group(0), System::RealTime(RealTime::Stop)), at(990));
    let events = clocks(&mut reader, group(1), 9_000);
    assert_eq!(reader.group(), Some(group(1)));
    assert!(!has_a_place(&events), "{events:?}");
    // It goes on from the place it had reached, 48 clocks after its start.
    reader.receive(
        system(group(1), System::RealTime(RealTime::Continue)),
        at(9_970),
    );
    let events = clocks(&mut reader, group(1), 9_980);
    assert_eq!(start_position(&events), beats(2.0), "{events:?}");
    assert!(has_a_place(&events));
}

/// A chosen device that skips some clocks and plays on keeps its turn, and after 2 s it does not.
#[test]
fn a_device_that_skipped_some_clocks_still_plays() {
    for (gap, keeps) in [(200, true), (500, true), (1_900, true), (2_100, false)] {
        let mut reader = playing();
        let events = clocks(&mut reader, group(0), 940 + gap);
        assert_eq!(has_a_place(&events), keeps, "{gap}: {events:?}");
        let stopped = events
            .iter()
            .any(|event| matches!(event, SourceEvent::Stop { .. }));
        assert_eq!(stopped, !keeps, "{gap}: {events:?}");
        reader.receive(start(group(1)), at(1_900 + gap));
        reader.receive(clock(group(1)), at(1_901 + gap));
        assert_eq!(reader.group(), Some(group(u8::from(!keeps))), "{gap}");
    }
}

/// While the chosen device is lost another can start at once, whether or not the caller asked.
#[test]
fn a_device_that_starts_does_not_wait_for_one_that_is_lost() {
    for is_asked_lost in [false, true] {
        let mut reader = playing();
        if is_asked_lost {
            assert!(reader.on_timeout(at(1_300)).is_some());
        }
        reader.receive(start(group(1)), at(1_400));
        let events = reader.receive(clock(group(1)), at(1_401));
        assert_eq!(reader.group(), Some(group(1)), "{is_asked_lost}");
        assert_eq!(
            start_position(&events),
            beats(0.0),
            "{is_asked_lost}: {events:?}"
        );
    }
}

/// A Start that waits for its clock is still to come when the silence before that clock makes the
/// source that was lost a stopped one.
#[test]
fn a_start_after_a_loss_waits_out_a_silence() {
    let mut reader = playing();
    reader.receive(start(group(0)), at(5_000));
    let events = reader.receive(clock(group(0)), at(7_100));
    let stop = SourceEvent::Stop {
        at: at(7_100),
        position: None,
    };
    assert_eq!(events.first(), Some(&stop), "{events:?}");
    assert_eq!(start_position(&events), beats(0.0), "{events:?}");
}

/// What a reader makes of a Full Message of five seconds and then a NAK to `device`, the NAK
/// after time code that runs.
fn taken_from(mut reader: PacketReader, device: Recipient) -> (bool, bool) {
    let time = TimeCode::new(Rate::Fps25, labels(0, 0, 5, 0)).unwrap();
    let message = Universal::RealTime(Universally::MidiTimeCode(mtc::Message::FullMessage(time)));
    let mut located = Vec::new();
    for packet in sysex_to(device, group(0), message) {
        located.extend(reader.receive(packet, at(0)));
    }
    // Two cycles of Quarter Frames start it.
    for piece in 0..16 {
        let cycle = TimeCode::from_frame_count(125 + 2 * (piece / 8), Rate::Fps25);
        let frame = cycle.quarter_frames().frames()[(piece % 8) as usize];
        let message = System::Common(Common::QuarterFrame(frame));
        reader.receive(system(group(0), message), at(10 + piece * 10));
    }
    let nak = sample_dump::Message::Handshake(Handshake {
        flag: HandshakeFlag::Nak,
        packet: U7::new(0).unwrap(),
    });
    let mut stopped = Vec::new();
    for packet in sysex_to(
        device,
        group(0),
        Universal::NonRealTime(NonRealTime::SampleDump(nak)),
    ) {
        stopped.extend(reader.receive(packet, at(170)));
    }
    (
        matches!(located.as_slice(), [SourceEvent::Locate { .. }]),
        matches!(stopped.as_slice(), [SourceEvent::Stop { .. }]),
    )
}

fn to(device: u8) -> Recipient {
    Recipient::Device(DeviceId::new(device).unwrap())
}

#[test]
fn a_message_to_any_device_id_is_taken() {
    for device in [Recipient::AllCall, to(0), to(5), to(0x7E)] {
        let reader = PacketReader::time_code(labels(0, 0, 0, 0));
        assert_eq!(taken_from(reader, device), (true, true), "{device:?}");
    }
}

#[test]
fn a_reader_for_a_device_takes_its_own_id_and_all() {
    for (device, taken) in [
        (to(5), true),
        (Recipient::AllCall, true),
        (to(6), false),
        (to(0), false),
    ] {
        let start = labels(0, 0, 0, 0);
        let reader = PacketReader::time_code_for_device(start, DeviceId::new(5).unwrap());
        assert_eq!(taken_from(reader, device), (taken, taken), "{device:?}");
    }
}
