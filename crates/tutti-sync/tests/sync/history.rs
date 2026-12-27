//! The part of the tempo map already played stays as it was: whatever is placed by the seconds
//! since a beat does not move.

use crate::random::Random;
use crate::rig::{BLOCK, Rig, Source, bpm};
use tutti_sync::tutti_timeline::tutti_tempo::{TempoMap, TempoPoint};
use tutti_sync::tutti_timeline::{LoopRegion, PlayState};
use tutti_sync::tutti_units::{Beat, Frame, PlaybackRate, Seconds};
use tutti_sync::{AppTransport, FollowSettings, Freewheel, Position, Reading, SourceEvent};

/// The beats the transport has played, each with the seconds the map gave it then.
struct Played {
    /// Whether a beat keeps its time through stops and moves, as with a source that states
    /// beats. A source that states a time goes back to the app's map at each.
    through_moves: bool,
    beats: Vec<(Beat, f64)>,
    /// The block, its jumps and the seconds of its beat, while it played.
    last: Option<(u64, u64, f64)>,
    jumps: u64,
    /// How many beats were compared after a stop or a move.
    after_moves: usize,
    moved: bool,
}

impl Played {
    fn new(through_moves: bool) -> Self {
        Self {
            through_moves,
            beats: Vec::new(),
            last: None,
            jumps: 0,
            after_moves: 0,
            moved: false,
        }
    }

    /// Takes note of where the transport is, and asserts that each beat noted before still has
    /// its time, and that a block that played on took the time it did.
    fn check(&mut self, rig: &Rig) {
        let now = Frame::new(rig.now);
        let transport = rig.machine.transport().at(now);
        let position = transport.position_at(now);
        let map = transport.tempo_map();
        let playing = position.state == PlayState::Playing;
        let jumps = position.jumps.get();
        if jumps != self.jumps || !playing {
            self.moved = true;
            if !self.through_moves {
                self.beats.clear();
            }
        }
        // The song plays again from here on, so these get a new time.
        if jumps != self.jumps {
            self.beats.retain(|(beat, _)| *beat < position.beat);
        }
        for &(beat, seconds) in self.beats.iter().step_by(7) {
            let now = map.seconds_at(beat).get();
            // A tenth of a frame.
            assert!(
                (now - seconds).abs() < 2e-6,
                "block {}: beat {} was at {seconds} s and is at {now} s",
                rig.now / BLOCK,
                beat.get(),
            );
            self.after_moves += usize::from(self.moved);
        }
        let here = map.seconds_at(position.beat).get();
        if let Some((block, last_jumps, before)) = self.last
            && last_jumps == jumps
        {
            let real = (rig.now - block) as f64 / 48_000.0;
            assert!(
                (here - before - real).abs() < 2e-6,
                "block {}: {} s of the map in {real} s",
                rig.now / BLOCK,
                here - before,
            );
        }
        self.jumps = jumps;
        self.last = playing.then_some((rig.now, jumps, here));
        if playing {
            self.beats.push((position.beat, here));
        }
    }
}

/// A clock whose tempo wanders, with readings that arrive unevenly, that locates, stops and
/// starts.
#[test]
fn a_clock_moves_nothing_already_played() {
    let mut random = Random::new();
    let mut rig = Rig::new(FollowSettings::default());
    let mut source = Source::new(0.0, 150.0);
    let mut played = Played::new(true);
    rig.start(&mut source);
    for block in 1..4_000_u64 {
        if block % 40 == 0 {
            // The beat stays where it is; the tempo goes on from it.
            let beat = source.beat(rig.time());
            source.tempo = (source.tempo + random.jitter(2.0)).clamp(60.0, 200.0);
            source.started = rig.time() - (beat - source.shift) * 60.0 / source.tempo;
        }
        match block {
            // Back, and forth.
            1_500 => source.shift -= 6.0,
            2_200 => source.shift += 11.0,
            _ => {}
        }
        if block == 2_800 {
            let stop = SourceEvent::Stop {
                at: rig.instant(),
                position: Some(Position::Song(Beat::new(8.0))),
            };
            rig.step(&[stop]);
            for _ in 0..20 {
                rig.step(&[]);
                played.check(&rig);
            }
            source.shift = 0.0;
            rig.start(&mut source);
        }
        let reading = SourceEvent::Timing {
            at: rig.instant(),
            reading: Reading::Song {
                beat: Some(Beat::new(source.beat(rig.time() + random.jitter(0.002)))),
                tempo: Some(bpm(source.tempo + random.jitter(0.3))),
            },
            locked: true,
        };
        rig.step(&[reading]);
        played.check(&rig);
    }
    assert!(rig.follower.status().slips >= 2);
    // Long stretches were compared, over many corrections, moves and the stop.
    assert!(played.beats.len() > 1_000, "{}", played.beats.len());
    assert!(played.after_moves > 1_000, "{}", played.after_moves);
    assert!(rig.machine.transport().tempo_map().points().len() > 40);
}

/// The same for a time code, over an app's map with ramps in beats and in time.
#[test]
fn a_time_code_moves_nothing_already_played() {
    let point = |beat, tempo| (Beat::new(beat), bpm(tempo));
    let song = TempoMap::new(
        [
            (point(0.0, 120.0), 0),
            (point(8.0, 90.0), 1),
            (point(16.0, 150.0), 0),
            (point(20.0, 100.0), 2),
            (point(60.0, 130.0), 0),
        ]
        .map(|((beat, tempo), law)| match law {
            1 => TempoPoint::ramp_time(beat, tempo),
            2 => TempoPoint::ramp_beats(beat, tempo),
            _ => TempoPoint::step(beat, tempo),
        }),
    )
    .unwrap();
    let mut random = Random::new();
    let code = FollowSettings {
        freewheel: Freewheel::For(Seconds::new(0.25)),
        ..FollowSettings::default()
    };
    let mut rig = Rig::of(code, song.clone(), None);
    let mut played = Played::new(false);
    let (mut time, mut speed) = (0.0, 1.0);
    for block in 0..5_000_u64 {
        if block % 40 == 0 {
            speed = (speed + random.jitter(0.01)).clamp(0.9, 1.1);
        }
        if block == 3_000 {
            time -= 3.0;
        }
        time += speed * BLOCK as f64 / 48_000.0;
        let reading = SourceEvent::Timing {
            at: rig.instant(),
            reading: Reading::Time {
                time: Some(Seconds::new(time + random.jitter(0.002))),
                speed: PlaybackRate::new(speed + random.jitter(0.001)),
            },
            locked: true,
        };
        rig.step(&[reading]);
        played.check(&rig);
    }
    // The app's map is not what corrections made of it.
    assert_eq!(rig.follower.app_tempo_map(rig.machine.transport()), &song);
    assert!(rig.machine.transport().tempo_map().points().len() > 40);
}

/// A follower that was told the app's tempo and loop gives those back, not what the transport
/// still had at its first look.
#[test]
fn the_app_is_what_the_follower_was_given() {
    let app = AppTransport {
        tempo_map: TempoMap::constant(bpm(100.0)),
        loop_region: LoopRegion::new(Beat::ZERO, Beat::new(4.0)),
    };
    let mut rig = Rig::new(FollowSettings::default());
    rig.follower = rig.follower.clone().with_app(app.clone());
    let mut source = Source::new(0.0, 90.0);
    rig.start(&mut source);
    rig.roll(&source, 100);
    assert_eq!(rig.follower.app(), Some(&app));
    let commands = rig.follower.clone().unfollow();
    rig.give(&commands);
    for _ in 0..5 {
        rig.render();
    }
    let transport = rig.machine.transport().at(Frame::new(rig.now));
    assert_eq!(transport.tempo_map(), &app.tempo_map);
    assert_eq!(transport.loop_region(), app.loop_region);
}

/// A follower rolling with a clock at 150 bpm for four seconds, with its beats noted.
fn clock_rolling() -> (Rig, Source, Played) {
    let mut rig = Rig::new(FollowSettings::default());
    let mut source = Source::new(0.0, 150.0);
    let mut played = Played::new(true);
    rig.start(&mut source);
    for _ in 0..400 {
        rig.follow(&source);
        played.check(&rig);
    }
    (rig, source, played)
}

/// The seconds of the map from `beat` to the playhead: how far into itself a clip at recording
/// speed that started there is.
fn into_clip(rig: &Rig, beat: Beat) -> f64 {
    let now = Frame::new(rig.now);
    let transport = rig.machine.transport().at(now);
    let map = transport.tempo_map();
    (map.seconds_at(transport.position_at(now).beat) - map.seconds_at(beat)).get()
}

/// Steps with `events` once, then `blocks` blocks with what `reading` gives, noting each.
fn go_on(
    rig: &mut Rig,
    played: &mut Played,
    events: &[SourceEvent],
    blocks: u64,
    reading: impl Fn(&Rig) -> Option<SourceEvent>,
) {
    rig.step(events);
    played.check(rig);
    for _ in 0..blocks {
        match reading(rig) {
            Some(reading) => rig.step(&[reading]),
            None => rig.step(&[]),
        };
        played.check(rig);
    }
}

/// The clocks of a stopped source: a tempo and no position.
fn idle_clock(rig: &Rig, tempo: f64) -> Option<SourceEvent> {
    Some(SourceEvent::Timing {
        at: rig.instant(),
        reading: Reading::Song {
            beat: None,
            tempo: Some(bpm(tempo)),
        },
        locked: true,
    })
}

/// Stops the transport on the beat it is on, with the source's clocks going on at 120 bpm for
/// two seconds, and returns that beat.
fn stop_for_two_seconds(rig: &mut Rig, played: &mut Played) -> f64 {
    let at = rig.beat_at(Frame::new(rig.now));
    let stop = SourceEvent::Stop {
        at: rig.instant(),
        position: Some(Position::Song(Beat::new(at))),
    };
    go_on(rig, played, &[stop], 200, |rig| idle_clock(rig, 120.0));
    assert!(!rig.playing());
    at
}

/// The source playing from `beat` on at `tempo`, from now.
fn playing_from(rig: &Rig, beat: f64, tempo: f64) -> Source {
    let mut source = Source::new(rig.time(), tempo);
    source.shift = beat;
    source
}

fn start_at(rig: &Rig, beat: f64) -> SourceEvent {
    SourceEvent::Start {
        at: rig.instant(),
        position: Position::Song(Beat::new(beat)),
    }
}

/// Rolls with `source` for `blocks` blocks after its Start at `beat`.
fn play_from(rig: &mut Rig, played: &mut Played, source: &Source, beat: f64, blocks: u64) {
    let events = [start_at(rig, beat), rig.reading(source)];
    go_on(rig, played, &events, blocks, |rig| {
        Some(rig.reading(source))
    });
    assert!(rig.playing());
}

/// A pause, other clocks meanwhile, and a continue: a clip goes on where it was.
#[test]
fn a_clock_paused_and_continued_leaves_a_clip_where_it_was() {
    let (mut rig, _, mut played) = clock_rolling();
    let start = Beat::new(2.0);
    let beat = stop_for_two_seconds(&mut rig, &mut played);
    let paused = into_clip(&rig, start);
    let source = playing_from(&rig, beat, 120.0);
    play_from(&mut rig, &mut played, &source, beat, 8);
    // The clip has gone on by the beats played since, and by nothing else.
    let since = (rig.beat_at(Frame::new(rig.now)) - beat) * 60.0 / 120.0;
    let now = into_clip(&rig, start);
    assert!(
        (now - paused - since).abs() < 0.005,
        "{paused} {now} {since}"
    );
}

/// A slip of two beats moves a clip by the two beats, at the tempo then.
#[test]
fn a_slip_moves_a_clip_by_the_beats_moved() {
    let (mut rig, mut source, mut played) = clock_rolling();
    let start = Beat::new(2.0);
    let before = into_clip(&rig, start);
    let (frame, slips) = (rig.now, rig.follower.status().slips);
    source.shift = 2.0;
    for _ in 0..100 {
        rig.follow(&source);
        played.check(&rig);
    }
    assert_eq!(rig.follower.status().slips, slips + 1);
    let real = (rig.now - frame) as f64 / 48_000.0;
    let moved = 2.0 * 60.0 / 150.0;
    let after = into_clip(&rig, start);
    assert!(
        (after - before - real - moved).abs() < 0.03,
        "{}",
        after - before - real
    );
}

/// A locate back and then forward while stopped: the beats before where it went keep their
/// times, and what is played again gets new ones.
#[test]
fn a_locate_back_and_forward_keeps_the_times_before_it() {
    let (mut rig, _, mut played) = clock_rolling();
    let start = Beat::new(2.0);
    let from_start = |rig: &Rig, beat: f64| {
        let map = rig.machine.transport().at(Frame::new(rig.now)).tempo_map();
        (map.seconds_at(Beat::new(beat)) - map.seconds_at(start)).get()
    };
    stop_for_two_seconds(&mut rig, &mut played);
    let at_four = from_start(&rig, 4.0);
    for beat in [4.0, 6.0] {
        let locate = SourceEvent::Locate {
            position: Position::Song(Beat::new(beat)),
        };
        go_on(&mut rig, &mut played, &[locate], 20, |rig| {
            idle_clock(rig, 120.0)
        });
        assert!((rig.beat_at(Frame::new(rig.now)) - beat).abs() < 1e-9);
        assert!((from_start(&rig, 4.0) - at_four).abs() < 1e-6);
    }
    // Beats 4 to 6 were not played since the move back: they go at the source's 120 bpm now.
    assert!((from_start(&rig, 6.0) - at_four - 1.0).abs() < 0.01);
    let source = playing_from(&rig, 6.0, 120.0);
    play_from(&mut rig, &mut played, &source, 6.0, 100);
    assert!((from_start(&rig, 4.0) - at_four).abs() < 1e-6);
}

/// A source that goes silent until the freewheel stops the transport, and then starts again.
#[test]
fn a_freewheel_that_stops_and_starts_again_keeps_the_past() {
    let (mut rig, _, mut played) = clock_rolling();
    let start = Beat::new(2.0);
    let lost = SourceEvent::Lost { at: rig.instant() };
    go_on(&mut rig, &mut played, &[lost], 200, |_| None);
    assert!(!rig.playing());
    let stopped = into_clip(&rig, start);
    let beat = rig.beat_at(Frame::new(rig.now));
    let source = playing_from(&rig, beat, 120.0);
    play_from(&mut rig, &mut played, &source, beat, 100);
    let since = (rig.beat_at(Frame::new(rig.now)) - beat) * 60.0 / 120.0;
    let now = into_clip(&rig, start);
    assert!(
        (now - stopped - since).abs() < 0.02,
        "{stopped} {now} {since}"
    );
}
