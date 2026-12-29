use crate::common::at;
use crate::rig::{AHEAD, BLOCK, CORRECTION, OUTPUT, Rig, Source, ahead, bpm};
use tutti_sync::tutti_timeline::tutti_tempo::TempoMap;
use tutti_sync::tutti_timeline::{At, Command, LoopRegion, PlayState, Playback, StopMode};
use tutti_sync::tutti_units::{Beat, Frame, Samples, Seconds};
use tutti_sync::{
    Ask, Commands, FollowSettings, Following, Freewheel, Heard, Intent, Position, Reading,
    SourceEvent,
};

const CLOCK: FollowSettings = FollowSettings {
    offset: Seconds::new(0.0),
    freewheel: Freewheel::For(Seconds::new(1.0)),
};

/// A follower rolling with a source at `tempo` bpm for two seconds, long enough to be within
/// reach of it.
fn rolling(tempo: f64) -> (Rig, Source) {
    let mut rig = Rig::new(CLOCK);
    let mut source = Source::new(0.0, tempo);
    rig.start(&mut source);
    rig.roll(&source, 1_500);
    assert_eq!(rig.follower.status().following, Following::Rolling);
    (rig, source)
}

fn stopped_beat(rig: &Rig) -> f64 {
    match rig.machine.transport().playback() {
        Playback::Stopped { beat } => beat.get(),
        Playback::Playing { .. } => panic!("the transport rolls"),
    }
}

fn region() -> LoopRegion {
    LoopRegion::new(Beat::new(0.0), Beat::new(4.0)).unwrap()
}

fn tempo_sent(commands: &[Command]) -> Option<f64> {
    commands.iter().find_map(|command| match command {
        Command::Tempo { map, .. } => Some(ahead(map)),
        _ => None,
    })
}

fn seeks(commands: &[Command]) -> bool {
    commands.iter().any(|c| matches!(c, Command::Seek { .. }))
}

#[test]
fn a_start_plays_from_the_downbeat_at_the_source_tempo() {
    let mut rig = Rig::new(CLOCK);
    let mut source = Source::new(0.0, 100.0);
    let target = rig.target();
    let commands = rig.start(&mut source);
    let at = At::Frame(target);
    assert_eq!(
        commands.as_slice(),
        [
            Command::Play { at },
            Command::Tempo {
                map: TempoMap::constant(bpm(100.0)),
                at
            },
        ]
    );
    // Nothing more while they have not taken effect.
    assert!(rig.follow(&source).is_empty());
    assert!(rig.follow(&source).is_empty());
    assert!(rig.playing());
    assert!(rig.beat_at(target).abs() < 1e-9);
    assert_eq!(
        rig.machine.transport().tempo_map().constant_tempo(),
        Some(bpm(100.0))
    );
}

/// The first reading arrives 300 ms after the instant it states: at 100 bpm the source is
/// 0.57 beats on when the first frame is heard, past the slip limit.
#[test]
fn a_start_too_late_to_catch_up_begins_where_the_source_is() {
    let mut rig = Rig::new(CLOCK);
    let source = Source::new(rig.time() - 0.3, 100.0);
    let start = SourceEvent::Start {
        at: at(source.started),
        position: Position::Song(Beat::ZERO),
    };
    let reading = rig.reading(&source);
    let target = rig.target();
    let commands = rig.step(&[start, reading]);
    assert!(seeks(&commands));
    rig.roll(&source, 2);
    assert!(rig.behind(&source, target).abs() < 1e-4);
    assert_eq!(rig.follower.status().slips, 0);
}

#[test]
fn a_start_while_rolling_moves_at_once_and_counts_no_slip() {
    let (mut rig, mut source) = rolling(120.0);
    let jumps = rig
        .machine
        .transport()
        .at(Frame::new(rig.now))
        .position_at(Frame::new(rig.now))
        .jumps;
    let target = rig.target();
    let commands = rig.start(&mut source);
    assert!(seeks(&commands));
    assert!(!commands.contains(&Command::Play {
        at: At::Frame(target)
    }));
    rig.roll(&source, 4);
    let after = rig
        .machine
        .transport()
        .at(Frame::new(rig.now))
        .position_at(Frame::new(rig.now))
        .jumps;
    assert_eq!(after.get(), jumps.get() + 1);
    assert!(rig.behind(&source, Frame::new(rig.now)).abs() < 1e-4);
    assert_eq!(rig.follower.status().slips, 0);
}

/// A source's loop wrap is a Stop, a pointer and a Continue: between two steps it is one move.
#[test]
fn a_stop_and_a_start_between_steps_move_without_stopping() {
    let (mut rig, mut source) = rolling(120.0);
    let stop = SourceEvent::Stop {
        at: rig.instant(),
        position: Some(Position::Song(Beat::new(8.0))),
    };
    source.started = rig.time();
    source.shift = 4.0;
    let start = SourceEvent::Start {
        at: rig.instant(),
        position: Position::Song(Beat::new(4.0)),
    };
    let reading = rig.reading(&source);
    let commands = rig.step(&[stop, start, reading]);
    assert!(seeks(&commands));
    assert!(!commands.iter().any(|c| matches!(c, Command::Stop { .. })));
    for _ in 0..4 {
        rig.follow(&source);
        assert!(rig.playing());
    }
    assert!(rig.behind(&source, Frame::new(rig.now)).abs() < 1e-4);
}

/// Half a beat off: no move until it has been so for 500 ms of the clock's readings, then one.
#[test]
fn past_a_quarter_beat_for_half_a_second_it_moves_once() {
    let (mut rig, mut source) = rolling(120.0);
    let jumps = rig
        .machine
        .transport()
        .at(Frame::new(rig.now))
        .position_at(Frame::new(rig.now))
        .jumps;
    source.shift += 0.5;
    let from = rig.time();
    let moved = loop {
        let time = rig.time();
        if seeks(&rig.follow(&source)) {
            break time - from;
        }
        assert!(time - from < 1.0);
    };
    assert!((0.5..0.52).contains(&moved), "{moved}");
    rig.roll(&source, 200);
    assert_eq!(rig.follower.status().slips, 1);
    let after = rig
        .machine
        .transport()
        .at(Frame::new(rig.now))
        .position_at(Frame::new(rig.now))
        .jumps;
    assert_eq!(after.get(), jumps.get() + 1);
    assert!(rig.error().abs() < 1e-3);
}

/// A slip's seek starts the correction anew: the integral that had taken in a stated tempo
/// 0.5 % slow is gone, so the tempo given with the seek and the one after are the stated one.
#[test]
fn a_slip_seek_drops_the_integral() {
    let (mut rig, mut source) = rolling(120.0);
    source.stated = 0.995;
    rig.roll(&source, 3_000);
    source.shift += 1.0;
    let sent = loop {
        let commands = rig.follow(&source);
        if seeks(&commands) {
            break tempo_sent(&commands);
        }
    };
    let stated = 120.0 * 0.995;
    assert!((sent.unwrap() - stated).abs() < 1e-9, "{sent:?}");
    // By the next correction 250 ms at the stated tempo have fallen 1.25 ms behind. With the
    // old integral they would not have.
    rig.roll(&source, CORRECTION - 1);
    rig.follow(&source);
    assert!((rig.error() - 0.00125).abs() < 1e-4, "{}", rig.error());
}

#[test]
fn a_stop_drops_the_integral() {
    let (mut rig, mut source) = rolling(120.0);
    source.stated = 0.995;
    rig.roll(&source, 3_000);
    let stop = SourceEvent::Stop {
        at: rig.instant(),
        position: Some(Position::Song(Beat::new(16.0))),
    };
    rig.step(&[stop]);
    for _ in 0..10 {
        rig.step(&[]);
    }
    source.stated = 1.0;
    assert_fresh_start(&mut rig, &mut source);
}

#[test]
fn a_loss_drops_the_integral() {
    let (mut rig, mut source) = rolling(120.0);
    source.stated = 0.995;
    rig.roll(&source, 3_000);
    let lost = SourceEvent::Lost { at: rig.instant() };
    let commands = rig.step(&[lost]);
    // At once, at the source's tempo without the correction.
    assert_eq!(tempo_sent(&commands), Some(120.0 * 0.995));
    source.stated = 1.0;
    rig.roll(&source, 2 * CORRECTION);
    // With the integral still there the transport would run 0.5 % fast of a tempo now stated
    // right, and pass the source by 1.25 ms a correction.
    let commands = loop {
        let commands = rig.follow(&source);
        if let Some(sent) = tempo_sent(&commands) {
            break sent;
        }
    };
    let raise = commands / 120.0 - 1.0;
    let error = rig.error();
    assert!((raise - error).abs() < 0.0015, "{raise} for {error}");
}

/// Starts `source` again and checks the errors against a follower that never followed
/// anything.
fn assert_fresh_start(rig: &mut Rig, source: &mut Source) {
    let beat = stopped_beat(rig);
    source.shift = beat;
    rig.start(source);
    rig.roll(source, CORRECTION - 1);
    let errors = rig.corrections(source, 16);

    let mut new = Rig::new(CLOCK);
    let mut plain = Source::new(0.0, source.tempo);
    new.start(&mut plain);
    new.roll(&plain, CORRECTION - 1);
    let expected = new.corrections(&plain, 16);
    for (k, (error, expected)) in errors.iter().zip(expected).enumerate() {
        assert!((error - expected).abs() < 1e-4, "{k}: {error} {expected}");
    }
}

#[test]
fn a_stop_pauses_on_the_source_position() {
    let (mut rig, _) = rolling(120.0);
    let stop = SourceEvent::Stop {
        at: rig.instant(),
        position: Some(Position::Song(Beat::new(16.0))),
    };
    let at = At::Frame(rig.target());
    let commands = rig.step(&[stop]);
    // The beats after 16 are to play at the tempo now, not at what corrections gave them.
    let sent = commands.iter().find_map(|command| match command {
        Command::Tempo { map, .. } => Some(map.tempo_at(Beat::new(16.0))),
        _ => None,
    });
    assert_eq!(sent, Some(bpm(120.0)));
    assert_eq!(
        commands[..2],
        [
            Command::Stop {
                at,
                mode: StopMode::Pause
            },
            Command::Seek {
                to: Beat::new(16.0),
                at
            }
        ]
    );
    for _ in 0..10 {
        rig.step(&[]);
    }
    assert_eq!(stopped_beat(&rig), 16.0);
    assert_eq!(rig.follower.status().following, Following::Armed);
    // Clocks that go on while stopped carry a tempo and no position.
    let idle = SourceEvent::Timing {
        at: rig.instant(),
        reading: Reading::Song {
            beat: None,
            tempo: Some(bpm(90.0)),
        },
        locked: true,
    };
    rig.step(&[idle]);
    idle_blocks(&mut rig);
    assert!(!rig.playing());
    let map = rig.machine.transport().tempo_map();
    assert_eq!(map.tempo_at(Beat::new(16.0)), bpm(90.0));
}

/// Thirty blocks with no events.
fn idle_blocks(rig: &mut Rig) {
    for _ in 0..30 {
        rig.step(&[]);
    }
}

#[test]
fn a_stop_before_the_start_has_taken_effect_leaves_it_stopped() {
    let mut rig = Rig::new(CLOCK);
    let mut source = Source::new(0.0, 120.0);
    rig.start(&mut source);
    let stop = SourceEvent::Stop {
        at: rig.instant(),
        position: Some(Position::Song(Beat::new(0.0))),
    };
    rig.step(&[stop]);
    for _ in 0..10 {
        rig.step(&[]);
    }
    assert_eq!(stopped_beat(&rig), 0.0);
}

#[test]
fn a_pointer_moves_a_stopped_transport() {
    let mut rig = Rig::new(CLOCK);
    let locate = SourceEvent::Locate {
        position: Position::Song(Beat::new(12.0)),
    };
    let at = At::Frame(rig.target());
    let commands = rig.step(&[locate]);
    assert_eq!(
        commands.as_slice(),
        [Command::Seek {
            to: Beat::new(12.0),
            at
        }]
    );
    for _ in 0..10 {
        assert!(rig.step(&[]).is_empty());
    }
    assert_eq!(stopped_beat(&rig), 12.0);
}

/// The app has the transport rolling when following begins: a pointer leaves it alone.
#[test]
fn a_pointer_leaves_a_rolling_app_alone() {
    let mut rig = Rig::new(CLOCK);
    rig.give(&[Command::Play { at: At::NextBlock }]);
    rig.render();
    let locate = SourceEvent::Locate {
        position: Position::Song(Beat::new(12.0)),
    };
    assert!(rig.step(&[locate]).is_empty());
    for _ in 0..10 {
        assert!(rig.step(&[]).is_empty());
    }
    assert!(rig.playing());
}

#[test]
fn a_reading_of_a_rolling_source_joins_it() {
    let mut rig = Rig::new(CLOCK);
    let source = Source::new(rig.time() - 30.0, 120.0);
    let commands = rig.follow(&source);
    assert!(seeks(&commands));
    rig.roll(&source, 3);
    assert!(rig.playing());
    assert!(rig.behind(&source, Frame::new(rig.now)).abs() < 1e-4);
}

/// A message stamped 10 ms after it was sent: the source is 10 ms further on than the stamp
/// says.
#[test]
fn the_offset_is_added_to_the_age_of_a_reading() {
    let mut rig = Rig::new(FollowSettings {
        offset: Seconds::new(0.010),
        ..CLOCK
    });
    let source = Source::new(rig.time() - 30.0, 120.0);
    rig.follow(&source);
    rig.roll(&source, 3);
    let behind = rig.behind(&source, Frame::new(rig.now));
    assert!((behind + 0.010).abs() < 1e-4, "{behind}");
}

#[test]
fn a_command_that_did_not_stand_is_given_again() {
    let (mut rig, source) = rolling(120.0);
    rig.give(&[Command::Stop {
        at: At::NextBlock,
        mode: StopMode::Pause,
    }]);
    rig.render();
    assert!(!rig.playing());
    let commands = rig.follow(&source);
    assert!(seeks(&commands));
    rig.roll(&source, 4);
    assert!(rig.playing());
    assert!(rig.behind(&source, Frame::new(rig.now)).abs() < 1e-4);
}

/// One second from the loss, by the instant the frame is heard, the transport stops. Ticks
/// afterwards do not start it: a Start does.
#[test]
fn a_freewheel_ends_in_a_stop_that_only_a_start_leaves() {
    let (mut rig, mut source) = rolling(120.0);
    let lost_at = rig.time();
    let lost = SourceEvent::Lost { at: rig.instant() };
    rig.step(&[lost]);
    assert_eq!(
        rig.follower.status().following,
        Following::Freewheeling { since: at(lost_at) }
    );
    assert_eq!(rig.follower.deadline(), Some(at(lost_at + 1.0)));
    let stopped_after = loop {
        let heard = rig.time() + AHEAD;
        let commands = rig.step(&[]);
        if commands.iter().any(|c| matches!(c, Command::Stop { .. })) {
            // It stops where it has got to.
            assert!(!seeks(&commands));
            break heard - lost_at;
        }
        assert!(heard - lost_at < 1.1);
        assert!(rig.playing());
    };
    assert!((1.0..1.011).contains(&stopped_after), "{stopped_after}");
    assert_eq!(rig.follower.deadline(), None);
    rig.roll(&source, 100);
    assert!(!rig.playing());
    source.shift = 0.0;
    rig.start(&mut source);
    rig.roll(&source, 4);
    assert!(rig.playing());
}

#[test]
fn an_unlimited_freewheel_never_stops() {
    let mut rig = Rig::new(FollowSettings {
        freewheel: Freewheel::Unlimited,
        ..CLOCK
    });
    let mut source = Source::new(0.0, 120.0);
    rig.start(&mut source);
    rig.roll(&source, 100);
    let lost = SourceEvent::Lost { at: rig.instant() };
    rig.step(&[lost]);
    assert_eq!(rig.follower.deadline(), None);
    for _ in 0..1_000 {
        rig.step(&[]);
    }
    assert!(rig.playing());
}

/// Back inside the freewheel a beat off: nothing moves until the source is locked again, then
/// the slip rule does.
#[test]
fn a_source_that_returns_is_not_moved_to_until_it_is_locked() {
    let (mut rig, mut source) = rolling(120.0);
    let lost = SourceEvent::Lost { at: rig.instant() };
    rig.step(&[lost]);
    for _ in 0..20 {
        rig.step(&[]);
    }
    source.shift += 1.0;
    for _ in 0..100 {
        let mut reading = rig.reading(&source);
        if let SourceEvent::Timing { locked, .. } = &mut reading {
            *locked = false;
        }
        assert!(!seeks(&rig.step(&[reading])));
        assert_eq!(rig.follower.status().following, Following::Rolling);
    }
    let moved = (0..100).any(|_| seeks(&rig.follow(&source)));
    assert!(moved);
}

#[test]
fn the_users_stop_disarms_until_play() {
    let (mut rig, mut source) = rolling(120.0);
    let reply = rig.follower.intent(
        Intent::Stop,
        rig.machine.transport(),
        Frame::new(rig.now),
        rig.waiting(),
    );
    assert_eq!(reply.ask, Some(Ask::Stop));
    assert_eq!(
        reply.commands.as_slice(),
        [Command::Stop {
            at: At::NextBlock,
            mode: StopMode::Pause
        }]
    );
    rig.give_own(&reply.commands);
    rig.roll(&source, 10);
    source.shift = 0.0;
    rig.start(&mut source);
    rig.roll(&source, 10);
    assert!(!rig.playing());
    assert_eq!(rig.follower.status().following, Following::Disarmed);

    let reply = rig.follower.intent(
        Intent::Play,
        rig.machine.transport(),
        Frame::new(rig.now),
        rig.waiting(),
    );
    // The source rolls already: there is nothing to ask of it.
    assert_eq!(reply, Default::default());
    rig.roll(&source, 10);
    assert!(rig.playing());
    assert!(rig.behind(&source, Frame::new(rig.now)).abs() < 1e-3);
}

#[test]
fn the_users_stop_before_the_start_has_taken_effect_cancels_it() {
    let mut rig = Rig::new(CLOCK);
    let mut source = Source::new(0.0, 120.0);
    rig.start(&mut source);
    let now = Frame::new(rig.now);
    let reply = rig
        .follower
        .intent(Intent::Stop, rig.machine.transport(), now, rig.waiting());
    // An app with no latency of its own: the stop takes effect a block before the start's frame.
    let stop = rig
        .machine
        .command(reply.commands[0].clone(), now)
        .unwrap()
        .id;
    rig.machine.advance(now);
    // Only the stop is due on this frame, so what else ended on it, given before the stop, is
    // the start, cancelled.
    let ended: Vec<_> = rig.machine.finished().iter().map(|end| end.id).collect();
    assert_eq!(ended.len(), 2, "{ended:?}");
    assert_eq!(ended[0], stop);
    assert!(ended[1] < stop);
    assert_eq!(
        reply.commands.as_slice(),
        [Command::Stop {
            at: At::NextBlock,
            mode: StopMode::Pause
        }]
    );
    rig.roll(&source, 10);
    assert!(!rig.playing());
}

#[test]
fn the_users_stop_on_the_starts_frame_leaves_nothing_rolling() {
    let mut rig = Rig::new(CLOCK);
    let mut source = Source::new(0.0, 120.0);
    let target = rig.target();
    rig.start(&mut source);
    let reply = rig.follower.intent(
        Intent::Stop,
        rig.machine.transport(),
        Frame::new(rig.now),
        rig.waiting(),
    );
    // The first frame the app has not rendered, past its latency, is the start's own.
    assert_eq!(Frame::new(rig.now + BLOCK), target);
    rig.give_own(&reply.commands);
    let at_target = rig.machine.transport().at(target).position_at(target);
    assert_ne!(at_target.state, PlayState::Playing);
    rig.roll(&source, 10);
    assert!(!rig.playing());
}

#[test]
fn play_and_seek_ask_the_source() {
    let mut rig = Rig::new(CLOCK);
    let transport = rig.machine.transport().clone();
    let now = Frame::new(rig.now);
    let play = rig
        .follower
        .intent(Intent::Play, &transport, now, rig.waiting());
    assert_eq!(play.ask, Some(Ask::Play));
    assert!(play.commands.is_empty());
    let seek = rig
        .follower
        .intent(Intent::Seek(Beat::new(8.0)), &transport, now, rig.waiting());
    assert_eq!(seek.ask, Some(Ask::Locate(Beat::new(8.0))));
    assert!(seek.commands.is_empty());
}

/// The loop is off once the source owns the position, not before; the app's edits to tempo and
/// loop are not heard, and are kept as the app's.
#[test]
fn the_apps_tempo_and_loop_keep_the_edits_made_while_following() {
    let mut rig = Rig::looped(CLOCK, Some(region()));
    let idle = SourceEvent::Timing {
        at: rig.instant(),
        reading: Reading::Song {
            beat: None,
            tempo: Some(bpm(90.0)),
        },
        locked: true,
    };
    let commands = rig.step(&[idle]);
    assert_eq!(tempo_sent(&commands), Some(90.0));
    assert!(!commands.iter().any(|c| matches!(c, Command::Loop { .. })));
    idle_blocks(&mut rig);
    assert_eq!(rig.machine.transport().loop_region(), Some(region()));

    let mut source = Source::new(0.0, 90.0);
    let commands = rig.start(&mut source);
    let loop_off = |command: &Command| matches!(command, Command::Loop { region: None, .. });
    assert!(commands.iter().any(loop_off));
    rig.roll(&source, 10);
    assert_eq!(rig.machine.transport().loop_region(), None);

    let edited = LoopRegion::new(Beat::new(4.0), Beat::new(8.0)).unwrap();
    for intent in [
        Intent::Tempo(TempoMap::constant(bpm(77.0))),
        Intent::Loop(Some(edited)),
    ] {
        let reply = rig.follower.intent(
            intent,
            rig.machine.transport(),
            Frame::new(rig.now),
            rig.waiting(),
        );
        assert_eq!(reply, Default::default());
    }
    // A source that states beats is not moved by the app's tempo.
    assert!(!seeks(&rig.follow(&source)));
    rig.roll(&source, 100);
    // The source's 90 bpm, within the 2 % of the correction.
    let heard = ahead(rig.machine.transport().tempo_map());
    assert!((heard - 90.0).abs() <= 1.8 + 1e-9, "{heard}");

    let app = rig.follower.app().unwrap();
    assert_eq!(app.tempo_map.constant_tempo(), Some(bpm(77.0)));
    assert_eq!(app.loop_region, Some(edited));
}

/// While unlocked a tempo is sent at once, but never before the one ahead has taken effect:
/// that is on the second block after the step that gave it.
#[test]
fn nothing_is_corrected_while_a_command_has_not_taken_effect() {
    let (mut rig, mut source) = rolling(120.0);
    let given: Vec<bool> = (0..12)
        .map(|step| {
            source.stated = 1.0 + 0.001 * f64::from(step + 1);
            let mut reading = rig.reading(&source);
            if let SourceEvent::Timing { locked, .. } = &mut reading {
                *locked = false;
            }
            !rig.step(&[reading]).is_empty()
        })
        .collect();
    assert_eq!(given, [true, false, false].repeat(4));
}

#[test]
fn the_error_stays_readable_between_comparisons() {
    let (mut rig, mut source) = rolling(120.0);
    source.shift += 0.02;
    for _ in 0..60 {
        rig.follow(&source);
        // 10 ms off, at most: a reading, not a gap, on every step.
        let error = rig.error();
        assert!((0.0..0.0101).contains(&error), "{error}");
    }
}

/// The same loop wrap with a step between the Stop and the Start: the transport has not
/// stopped yet when the Start is taken, so it moves to where the source is, as above, and does
/// not play the start position late.
#[test]
fn a_start_one_step_after_a_stop_moves_to_where_the_source_is() {
    let (mut rig, mut source) = rolling(120.0);
    let stop = SourceEvent::Stop {
        at: rig.instant(),
        position: Some(Position::Song(Beat::new(8.0))),
    };
    rig.step(&[stop]);
    source.started = rig.time();
    source.shift = 4.0;
    let start = SourceEvent::Start {
        at: rig.instant(),
        position: Position::Song(Beat::new(4.0)),
    };
    let reading = rig.reading(&source);
    rig.step(&[start, reading]);
    for _ in 0..4 {
        rig.follow(&source);
    }
    assert!(rig.playing());
    let behind = rig.behind(&source, Frame::new(rig.now));
    assert!(behind.abs() < 1e-4, "{behind}");
}

/// Steps once with a reading of `source`, without advancing the machine over the block.
fn step_without_advance(rig: &mut Rig, source: &Source) -> Commands {
    let reading = rig.reading(source);
    rig.follower.source(reading);
    let now = Frame::new(rig.now);
    let heard = Heard {
        frame: now,
        at: at(rig.time() + OUTPUT),
    };
    let commands = rig.follower.step(
        rig.machine.transport(),
        heard,
        now,
        Samples::new(BLOCK as usize),
        // Nothing is said to wait: the queued changes are read from the snapshot.
        None,
    );
    rig.give(&commands);
    rig.now += BLOCK;
    commands
}

#[test]
fn queued_changes_count_before_the_machine_is_advanced_to_them() {
    let mut rig = Rig::looped(CLOCK, Some(region()));
    let mut source = Source::new(0.0, 100.0);
    source.started = rig.time();
    rig.follower.source(SourceEvent::Start {
        at: rig.instant(),
        position: Position::Song(Beat::ZERO),
    });
    let first = step_without_advance(&mut rig, &source);
    assert_eq!(first.len(), 3, "{first:?}");
    // The loop, the tempo and the play are queued and nothing advances to them: none is given
    // again.
    for block in 0..20 {
        let commands = step_without_advance(&mut rig, &source);
        assert!(commands.is_empty(), "block {block}: {commands:?}");
    }
    let now = Frame::new(rig.now);
    assert!(rig.playing());
    assert!(matches!(
        rig.machine.transport().playback(),
        Playback::Stopped { .. }
    ));
    // And the user's stop finds it rolling.
    let reply = rig
        .follower
        .intent(Intent::Stop, rig.machine.transport(), now, None);
    assert_eq!(
        reply.commands.as_slice(),
        [Command::Stop {
            at: At::NextBlock,
            mode: StopMode::Pause
        }]
    );
}

#[test]
fn the_apps_queued_tempo_and_loop_are_what_is_kept() {
    let mut rig = Rig::new(CLOCK);
    let target = rig.target();
    let at = At::Frame(target);
    let map = TempoMap::constant(bpm(90.0));
    rig.give(&[
        Command::Tempo {
            map: map.clone(),
            at,
        },
        Command::Loop {
            region: Some(region()),
            at,
        },
    ]);
    rig.follower.step(
        rig.machine.transport(),
        Heard {
            frame: Frame::ZERO,
            at: rig.instant(),
        },
        Frame::ZERO,
        Samples::new(BLOCK as usize),
        rig.waiting(),
    );
    let app = rig.follower.app().unwrap();
    assert_eq!(app.tempo_map, map);
    assert_eq!(app.loop_region, Some(region()));
}

/// Steps `rig`'s follower, which gives nothing to the machine itself, saying that the last of
/// its commands that wait takes effect on `waiting`.
fn step_saying(rig: &mut Rig, waiting: Option<Frame>) -> Commands {
    let now = Frame::new(rig.now);
    let heard = Heard {
        frame: now,
        at: at(rig.time() + OUTPUT),
    };
    let latency = Samples::new(BLOCK as usize);
    rig.follower
        .step(rig.machine.transport(), heard, now, latency, waiting)
}

/// A full queue refuses the seek. It does not wait, so the next step, a block on, gives it
/// again, two blocks ahead of its own first frame.
#[test]
fn a_refused_command_is_given_again_by_the_next_step() {
    let mut rig = Rig::new(CLOCK);
    rig.follower.source(SourceEvent::Locate {
        position: Position::Song(Beat::new(12.0)),
    });
    for block in 0..3 {
        let seek = Command::Seek {
            to: Beat::new(12.0),
            at: At::Frame(Frame::new((block + 2) * BLOCK)),
        };
        assert_eq!(step_saying(&mut rig, None).as_slice(), [seek]);
        rig.render();
    }
}

/// A source starts the song at beat 8, and the app then stops it: it goes back to beat 8, not to
/// where it stood before the source started.
#[test]
fn a_stop_that_returns_to_the_start_goes_to_where_the_source_started() {
    let mut rig = Rig::new(CLOCK);
    let mut source = Source::new(0.0, 120.0);
    source.shift = 8.0;
    rig.start(&mut source);
    rig.roll(&source, 10);
    let started_at = rig.machine.transport().roll_frame().unwrap();
    let began = rig.beat_at(started_at);
    assert!((began - 8.0).abs() < 0.25, "began on {began}");
    rig.give(&[Command::Stop {
        at: At::NextBlock,
        mode: StopMode::ReturnToStart,
    }]);
    rig.render();
    rig.render();
    assert_eq!(stopped_beat(&rig), began);
}

/// With one place left in the queue, a source that starts in the middle of the song at a tempo of its own needs a play,
/// a seek and a tempo map. They get the place one after the other, the play first, and the song ends up with the source.
/// A stop then gets it first too.
#[test]
fn one_free_place_is_enough_to_start_and_stop() {
    let mut rig = Rig::new(CLOCK);
    rig.fill_but_one();
    let mut source = Source::new(0.0, 90.0);
    source.shift = 8.0;
    rig.start(&mut source);
    rig.roll(&source, 2);
    assert!(rig.playing());
    rig.roll(&source, 100);
    let behind = rig.behind(&source, Frame::new(rig.now));
    assert!(behind.abs() < 0.01, "{behind} s");
    rig.step(&[SourceEvent::Stop {
        at: rig.instant(),
        position: None,
    }]);
    for _ in 0..2 {
        rig.step(&[]);
    }
    assert!(!rig.playing());
}

/// The graph's latency grows, so the seek takes effect ten blocks in and not two. Until then it
/// waits and is not given twice.
#[test]
fn a_command_moved_past_its_frame_is_not_given_twice() {
    let mut rig = Rig::new(CLOCK);
    rig.follower.source(SourceEvent::Locate {
        position: Position::Song(Beat::new(12.0)),
    });
    let commands = step_saying(&mut rig, None);
    let moved_to = Frame::new(10 * BLOCK);
    let id = rig
        .machine
        .command(commands[0].clone(), moved_to)
        .unwrap()
        .id;
    rig.render();
    for _ in 1..10 {
        let waiting = rig.machine.command_frame(id);
        assert_eq!(waiting, Some(moved_to));
        assert!(step_saying(&mut rig, waiting).is_empty());
        rig.render();
    }
    rig.render();
    assert_eq!(rig.machine.command_frame(id), None);
    assert!(step_saying(&mut rig, None).is_empty());
    assert_eq!(stopped_beat(&rig), 12.0);
}

/// A Start and a loss between two steps: the Start is still to be acted on when the source
/// returns, so the transport moves to it at once, locked or not.
#[test]
fn a_start_not_acted_on_before_a_loss_moves_the_transport_when_the_source_returns() {
    let mut rig = Rig::new(CLOCK);
    let source = Source::new(rig.time() - 1.0, 120.0);
    let start = SourceEvent::Start {
        at: rig.instant(),
        position: Position::Song(Beat::new(2.0)),
    };
    let lost = SourceEvent::Lost { at: rig.instant() };
    rig.step(&[start, lost]);
    for _ in 0..3 {
        rig.step(&[]);
    }
    let mut reading = rig.reading(&source);
    if let SourceEvent::Timing { locked, .. } = &mut reading {
        *locked = false;
    }
    let commands = rig.step(&[reading]);
    assert!(seeks(&commands), "{commands:?}");
}

/// The same, but the freewheel ends first, and the source then stops and is read again. The
/// Start is over with the freewheel: the transport joins the source where it is, beat 2 at the
/// reading and so 2.08 when the frame 40 ms on is heard, not the start position, beat 8.
#[test]
fn a_start_not_acted_on_is_over_with_the_freewheel() {
    let mut rig = Rig::new(CLOCK);
    let start = SourceEvent::Start {
        at: rig.instant(),
        position: Position::Song(Beat::new(8.0)),
    };
    let lost = SourceEvent::Lost { at: rig.instant() };
    rig.step(&[start, lost]);
    for _ in 0..120 {
        rig.step(&[]);
    }
    assert_eq!(rig.follower.status().following, Following::Armed);
    let stop = SourceEvent::Stop {
        at: rig.instant(),
        position: Some(Position::Song(Beat::ZERO)),
    };
    rig.step(&[stop]);
    for _ in 0..10 {
        rig.step(&[]);
    }
    assert_eq!(stopped_beat(&rig), 0.0);
    let source = Source::new(rig.time() - 1.0, 120.0);
    let commands = rig.follow(&source);
    let to = commands.iter().find_map(|command| match command {
        Command::Seek { to, .. } => Some(to.get()),
        _ => None,
    });
    assert!((to.unwrap() - 2.08).abs() < 1e-9, "{commands:?}");
}

/// A Stop or a Start after a loss says what the source does, so it is as any that started: a beat
/// off, it is moved to once after half a second, though no reading is locked.
#[test]
fn a_source_that_starts_after_a_loss_is_moved_to_without_a_lock() {
    for stops in [true, false] {
        let (mut rig, mut source) = rolling(120.0);
        let lost = SourceEvent::Lost { at: rig.instant() };
        rig.step(&[lost]);
        if stops {
            let stop = SourceEvent::Stop {
                at: rig.instant(),
                position: Some(Position::Song(Beat::ZERO)),
            };
            rig.step(&[stop]);
        }
        for _ in 0..10 {
            rig.step(&[]);
        }
        let unlocked = |rig: &Rig, source: &Source| {
            let mut reading = rig.reading(source);
            if let SourceEvent::Timing { locked, .. } = &mut reading {
                *locked = false;
            }
            reading
        };
        source.shift = 0.0;
        source.started = rig.time();
        let start = SourceEvent::Start {
            at: rig.instant(),
            position: Position::Song(Beat::ZERO),
        };
        let reading = unlocked(&rig, &source);
        rig.step(&[start, reading]);
        source.shift += 1.0;
        let moves: Vec<usize> = (0..100)
            .filter(|_| {
                let reading = unlocked(&rig, &source);
                seeks(&rig.step(&[reading]))
            })
            .collect();
        assert_eq!(moves.len(), 1, "a stop: {stops}, moved at {moves:?}");
        // A block is 10 ms.
        assert!(moves[0] >= 49, "a stop: {stops}, moved at {moves:?}");
    }
}

/// The seek is taken out of the queue before its frame. It does not wait, so the next step, a
/// block on, gives it again.
#[test]
fn a_command_taken_back_is_given_again_by_the_next_step() {
    let mut rig = Rig::new(CLOCK);
    rig.follower.source(SourceEvent::Locate {
        position: Position::Song(Beat::new(12.0)),
    });
    let commands = step_saying(&mut rig, None);
    let from = Frame::new(BLOCK);
    let id = rig.machine.command(commands[0].clone(), from).unwrap().id;
    let taken = rig.machine.cancel_if(from, |other, _| other == id);
    assert_eq!(taken.commands.len(), 1);
    rig.render();
    let waiting = rig.machine.command_frame(id);
    assert_eq!(waiting, None);
    let again = Command::Seek {
        to: Beat::new(12.0),
        at: At::Frame(Frame::new(3 * BLOCK)),
    };
    assert_eq!(step_saying(&mut rig, waiting).as_slice(), [again]);
}

/// The error is of a comparison made while rolling. After a loss there is none until the
/// next one.
#[test]
fn a_source_that_returns_shows_no_error_from_before_the_loss() {
    let mut rig = Rig::new(CLOCK);
    let mut source = Source::new(0.0, 120.0);
    rig.start(&mut source);
    rig.roll(&source, 4 * CORRECTION);
    assert!(rig.follower.status().error.is_some());
    let lost = SourceEvent::Lost { at: rig.instant() };
    rig.step(&[lost]);
    let reading = rig.reading(&source);
    rig.follower.source(reading);
    let status = rig.follower.status();
    assert_eq!(status.following, Following::Rolling);
    assert_eq!(status.error, None);
}
