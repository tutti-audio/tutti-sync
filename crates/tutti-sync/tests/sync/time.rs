//! A follower of a source that states a time, over the app's own tempo map.

use crate::common::at;
use crate::rig::{BLOCK, CORRECTION, ORIGIN, OUTPUT, Rig, bpm};
use tutti_sync::tutti_timeline::tutti_tempo::{TempoMap, TempoPoint};
use tutti_sync::tutti_timeline::{At, Command, LoopRegion, Playback};
use tutti_sync::tutti_units::{Beat, Frame, PlaybackRate, Seconds};
use tutti_sync::{
    Commands, FollowSettings, Following, Freewheel, Intent, Position, Reading, SourceEvent,
};

/// A freewheel of a quarter second: a time code's source sends no stop, only silence.
const CODE: FollowSettings = FollowSettings {
    offset: Seconds::new(0.0),
    freewheel: Freewheel::For(Seconds::new(0.25)),
};

/// A source that states `from` seconds at the input's time `started` and moves at `speed`.
#[derive(Clone, Copy)]
struct Tape {
    started: f64,
    from: f64,
    speed: f64,
    /// What its reader says its speed is, as a part of what it is.
    stated: f64,
}

impl Tape {
    /// Playing from `from` seconds, now.
    fn play(rig: &Rig, from: f64, speed: f64) -> Self {
        Self {
            started: rig.time(),
            from,
            speed,
            stated: 1.0,
        }
    }

    fn time(&self, input: f64) -> f64 {
        self.from + (input - self.started) * self.speed
    }

    fn reading(&self, rig: &Rig) -> SourceEvent {
        SourceEvent::Timing {
            at: rig.instant(),
            reading: Reading::Time {
                time: Some(Seconds::new(self.time(rig.time()))),
                speed: PlaybackRate::new(self.speed * self.stated),
            },
            locked: true,
        }
    }

    fn follow(&self, rig: &mut Rig) -> Commands {
        let reading = self.reading(rig);
        rig.step(&[reading])
    }

    fn roll(&self, rig: &mut Rig, blocks: u64) {
        for _ in 0..blocks {
            self.follow(rig);
        }
    }

    /// How far this source is ahead of the transport at `frame`, by `map`, in real seconds.
    fn behind(&self, rig: &Rig, map: &TempoMap, frame: Frame) -> f64 {
        let heard = ORIGIN + OUTPUT + frame.get() as f64 / 48_000.0;
        let here = map.seconds_at(Beat::new(rig.beat_at(frame)));
        (self.time(heard) - here.get()) / self.speed
    }
}

fn map_of(points: &[(f64, f64)]) -> TempoMap {
    TempoMap::new(
        points
            .iter()
            .map(|&(beat, tempo)| TempoPoint::step(Beat::new(beat), bpm(tempo))),
    )
    .unwrap()
}

/// 120 bpm for four beats, two seconds, then 60 bpm.
fn song() -> TempoMap {
    map_of(&[(0.0, 120.0), (4.0, 60.0)])
}

fn published(rig: &Rig) -> &TempoMap {
    rig.machine.transport().at(Frame::new(rig.now)).tempo_map()
}

fn tempos(map: &TempoMap) -> Vec<f64> {
    map.points().iter().map(|point| point.tempo.get()).collect()
}

fn stopped_beat(rig: &Rig) -> f64 {
    match rig.machine.transport().playback() {
        Playback::Stopped { beat } => beat.get(),
        Playback::Playing { .. } => panic!("the transport rolls"),
    }
}

/// Five seconds into the song is beat 4 + 3 = 7: the transport goes there and rolls, with the
/// loop off and the app's map as it is.
#[test]
fn a_time_reading_places_the_transport_by_the_apps_map() {
    let region = LoopRegion::new(Beat::new(0.0), Beat::new(2.0)).unwrap();
    let mut rig = Rig::of(CODE, song(), Some(region));
    let tape = Tape::play(&rig, 5.0, 1.0);
    let commands = tape.follow(&mut rig);
    assert!(!commands.iter().any(|c| matches!(c, Command::Tempo { .. })));
    tape.roll(&mut rig, 3);
    assert!(rig.playing());
    let now = Frame::new(rig.now);
    // Heard 20 ms after it is rendered, and 10 ms of it per block.
    let heard = 5.0 + rig.time() - tape.started + OUTPUT;
    assert!((rig.beat_at(now) - (4.0 + heard - 2.0)).abs() < 1e-4);
    assert_eq!(rig.machine.transport().loop_region(), None);
    assert_eq!(published(&rig), &song());
    let status = rig.follower.status();
    assert_eq!(
        (status.tempo, status.speed),
        (None, Some(PlaybackRate::UNITY))
    );
}

/// A time code has no downbeat to keep: a transport starts where the source is when the
/// first frame is heard, not where its Start was stated, 40 ms before.
#[test]
fn a_time_start_begins_where_the_source_then_is() {
    let mut rig = Rig::of(CODE, song(), None);
    let tape = Tape::play(&rig, 1.0, 1.0);
    let start = SourceEvent::Start {
        at: rig.instant(),
        position: Position::Time(Seconds::new(1.0)),
    };
    let reading = tape.reading(&rig);
    let target = rig.target();
    rig.step(&[start, reading]);
    rig.step(&[]);
    rig.step(&[]);
    assert!(tape.behind(&rig, &song(), target).abs() < 1e-4);
}

/// Across the tempo change at beat 4 nothing is commanded and nothing slips.
#[test]
fn a_time_source_follows_the_apps_tempo_changes() {
    let mut rig = Rig::of(CODE, song(), None);
    let tape = Tape::play(&rig, 0.0, 1.0);
    tape.follow(&mut rig);
    for _ in 0..400 {
        assert!(
            !tape
                .follow(&mut rig)
                .iter()
                .any(|c| matches!(c, Command::Tempo { .. } | Command::Seek { .. }))
        );
    }
    assert!(tape.behind(&rig, &song(), Frame::new(rig.now)).abs() < 1e-4);
    assert_eq!(rig.follower.status().slips, 0);
}

/// At speed 1.25 the map's 120 and 60 bpm are 150 and 75.
#[test]
fn the_apps_map_is_published_at_the_sources_speed() {
    let mut rig = Rig::of(CODE, song(), None);
    let tape = Tape::play(&rig, 0.0, 1.25);
    tape.roll(&mut rig, 500);
    assert_eq!(tempos(published(&rig)), [150.0, 75.0]);
    let now = Frame::new(rig.now);
    // By the published map the transport's beat is at the source's time over the speed, so
    // the app's map places it.
    assert!(tape.behind(&rig, &song(), now).abs() < 1e-4);
    assert_eq!(rig.follower.status().slips, 0);
}

/// The reader says 0.99 of a source that moves at 1: the correction makes up the hundredth.
#[test]
fn the_correction_raises_the_speed() {
    let mut rig = Rig::of(CODE, song(), None);
    let mut tape = Tape::play(&rig, 0.0, 1.0);
    tape.stated = 0.99;
    tape.roll(&mut rig, 6_000);
    // The follower also reads the source on by 40 ms at the stated speed, so it keeps the
    // transport 0.01 * 40 ms = 0.4 ms short, and reads no error there.
    let behind = tape.behind(&rig, &song(), Frame::new(rig.now));
    assert!((behind - 0.0004).abs() < 1e-4, "{behind}");
    assert!(rig.follower.status().error.unwrap().get().abs() < 1e-4);
    // The playhead is past beat 4, so what is ahead is the song's 60 bpm.
    let raised = crate::rig::ahead(published(&rig));
    assert!((raised - 60.0).abs() < 0.025, "{raised}");
    assert_eq!(rig.follower.status().slips, 0);
}

/// At twice the speed, 40 ms of the song's time is 20 ms of real time.
#[test]
fn the_error_of_a_time_source_is_in_real_seconds() {
    let mut rig = Rig::of(CODE, song(), None);
    let mut tape = Tape::play(&rig, 0.0, 2.0);
    tape.follow(&mut rig);
    // Twelve corrections' blocks, so the next step is one's.
    tape.roll(&mut rig, 12 * CORRECTION - 1);
    tape.from += 0.04;
    tape.follow(&mut rig);
    let error = rig.follower.status().error.unwrap().get();
    assert!((error - 0.02).abs() < 1e-3, "{error}");
}

/// A tempo point that 1.5 times takes past the largest tempo, and half does not: at 1.5 the
/// map is published as the app's, not as it was last scaled, and the slip rule keeps the
/// position.
#[test]
fn a_map_that_cannot_be_scaled_is_published_as_it_is() {
    let map = map_of(&[(0.0, 120.0), (1e9, f64::MAX)]);
    let mut rig = Rig::of(CODE, map.clone(), None);
    let slow = Tape::play(&rig, 0.0, 0.5);
    slow.roll(&mut rig, 100);
    assert_eq!(tempos(published(&rig))[0], 60.0);
    let fast = Tape::play(&rig, slow.time(rig.time()), 1.5);
    fast.roll(&mut rig, 300);
    // What was played stays, and the app's map is what is ahead.
    assert!(published(&rig).points().ends_with(&map.points()[1..]));
    assert!(rig.follower.status().slips >= 2);
    assert!(fast.behind(&rig, &map, Frame::new(rig.now)).abs() < 0.5);
}

/// The new map puts two seconds in at beat 3, not beat 4.
#[test]
fn a_new_tempo_map_moves_a_following_time_source() {
    let mut rig = Rig::of(CODE, song(), None);
    let tape = Tape::play(&rig, 1.0, 1.0);
    tape.roll(&mut rig, 100);
    let new = map_of(&[(0.0, 90.0)]);
    let now = Frame::new(rig.now);
    rig.follower.intent(
        Intent::Tempo(new.clone()),
        rig.machine.transport(),
        now,
        rig.waiting(),
    );
    let commands = tape.follow(&mut rig);
    assert!(commands.iter().any(|c| matches!(c, Command::Seek { .. })));
    tape.roll(&mut rig, 3);
    assert_eq!(published(&rig), &new);
    assert!(tape.behind(&rig, &new, Frame::new(rig.now)).abs() < 1e-4);
    assert_eq!(rig.follower.status().slips, 0);
}

#[test]
fn a_new_tempo_map_moves_a_freewheeling_transport() {
    let mut rig = Rig::of(CODE, song(), None);
    let tape = Tape::play(&rig, 1.0, 1.0);
    tape.roll(&mut rig, 100);
    let lost = SourceEvent::Lost { at: rig.instant() };
    rig.step(&[lost]);
    let new = map_of(&[(0.0, 90.0)]);
    let now = Frame::new(rig.now);
    rig.follower.intent(
        Intent::Tempo(new.clone()),
        rig.machine.transport(),
        now,
        rig.waiting(),
    );
    let commands = rig.step(&[]);
    assert!(commands.iter().any(|c| matches!(c, Command::Seek { .. })));
    rig.step(&[]);
    rig.step(&[]);
    assert_eq!(published(&rig), &new);
    assert!(tape.behind(&rig, &new, Frame::new(rig.now)).abs() < 1e-4);
    assert!(matches!(
        rig.follower.status().following,
        Following::Freewheeling { .. }
    ));
}

/// A time source that played `song` for a second from 1 s, and a new map to give the follower:
/// 90 bpm throughout.
fn played(freewheel: Freewheel) -> (Rig, Tape, TempoMap) {
    let settings = FollowSettings { freewheel, ..CODE };
    let mut rig = Rig::of(settings, song(), None);
    let tape = Tape::play(&rig, 1.0, 1.0);
    tape.roll(&mut rig, 100);
    (rig, tape, map_of(&[(0.0, 90.0)]))
}

fn give_map(rig: &mut Rig, map: &TempoMap) {
    let now = Frame::new(rig.now);
    let waiting = rig.waiting();
    rig.follower.intent(
        Intent::Tempo(map.clone()),
        rig.machine.transport(),
        now,
        waiting,
    );
}

fn lost(rig: &Rig) -> SourceEvent {
    SourceEvent::Lost { at: rig.instant() }
}

fn has_seek(commands: &Commands) -> bool {
    commands.iter().any(|c| matches!(c, Command::Seek { .. }))
}

/// A rolling transport is at no one place to compare with, so the move for a new map is given
/// until the transport has made a move, and then no more.
#[test]
fn a_refused_move_of_a_freewheeling_transport_is_given_again() {
    let (mut rig, tape, new) = played(Freewheel::Unlimited);
    let loss = lost(&rig);
    rig.step(&[loss]);
    give_map(&mut rig, &new);
    assert!(has_seek(&rig.step_refused(&[])));
    assert!(has_seek(&rig.step(&[])));
    let again = (0..20).filter(|_| has_seek(&rig.step(&[]))).count();
    assert_eq!(again, 0);
    assert!(tape.behind(&rig, &new, Frame::new(rig.now)).abs() < 1e-4);
}

/// The source is lost between the new map and the next step: the freewheeling transport still
/// moves.
#[test]
fn a_new_map_just_before_a_loss_moves_the_freewheeling_transport() {
    let (mut rig, tape, new) = played(Freewheel::Unlimited);
    give_map(&mut rig, &new);
    let loss = lost(&rig);
    assert!(has_seek(&rig.step(&[loss])));
    rig.step(&[]);
    assert!(tape.behind(&rig, &new, Frame::new(rig.now)).abs() < 1e-4);
}

/// The source returns between the new map and the next step: the transport moves at once, not
/// after half a second of being off.
#[test]
fn a_new_map_just_before_the_source_returns_moves_the_transport_at_once() {
    let (mut rig, tape, new) = played(Freewheel::Unlimited);
    let loss = lost(&rig);
    rig.step(&[loss]);
    give_map(&mut rig, &new);
    let reading = tape.reading(&rig);
    assert!(has_seek(&rig.step(&[reading])));
}

/// The source stops without saying where, while the move for a new map has not been made: the
/// stopped transport goes to where the source was last, by the new map.
#[test]
fn a_move_not_yet_made_is_made_by_a_stop_without_a_position() {
    let (mut rig, tape, new) = played(Freewheel::Unlimited);
    let loss = lost(&rig);
    rig.step(&[loss]);
    give_map(&mut rig, &new);
    rig.step_refused(&[]);
    let stop = SourceEvent::Stop {
        at: rig.instant(),
        position: None,
    };
    rig.step(&[stop]);
    for _ in 0..4 {
        rig.step(&[]);
    }
    // The last reading was of the 100th block, 0.99 s after the first.
    let last = new.beat_at_seconds(Seconds::new(tape.time(tape.started + 0.99)));
    assert!((stopped_beat(&rig) - last.get()).abs() < 1e-9);
}

/// The stop has no position and has not taken effect as the map changes: the transport goes to
/// where the source was last, by the new map.
#[test]
fn a_new_map_moves_a_transport_whose_stop_has_no_position() {
    let (mut rig, tape, new) = played(Freewheel::Unlimited);
    let stop = SourceEvent::Stop {
        at: rig.instant(),
        position: None,
    };
    rig.step(&[stop]);
    give_map(&mut rig, &new);
    for _ in 0..4 {
        rig.step(&[]);
    }
    let last = new.beat_at_seconds(Seconds::new(tape.time(tape.started + 0.99)));
    assert!((stopped_beat(&rig) - last.get()).abs() < 1e-9);
}

/// The app's transport rolls, and the map changes after the first reading of a source and before
/// the step that would join it: the transport moves at once.
#[test]
fn a_new_map_just_before_a_join_moves_a_rolling_transport_at_once() {
    let mut rig = Rig::of(CODE, song(), None);
    rig.give(&[Command::Play { at: At::NextBlock }]);
    rig.render();
    rig.render();
    let tape = Tape::play(&rig, 1.0, 1.0);
    rig.follower.source(tape.reading(&rig));
    give_map(&mut rig, &map_of(&[(0.0, 90.0)]));
    assert!(has_seek(&rig.step(&[])));
}

/// A transport stopped where the source stands moves with the map: 3 s is beat 4.5 at 90 bpm
/// and beat 5 in the song.
#[test]
fn a_new_tempo_map_moves_a_stopped_transport() {
    let mut rig = Rig::of(CODE, song(), None);
    rig.step(&[SourceEvent::Locate {
        position: Position::Time(Seconds::new(3.0)),
    }]);
    // Long enough that the move is done and forgotten.
    for _ in 0..CORRECTION {
        rig.step(&[]);
    }
    assert!((stopped_beat(&rig) - 5.0).abs() < 1e-9);
    let now = Frame::new(rig.now);
    let new = map_of(&[(0.0, 90.0)]);
    rig.follower.intent(
        Intent::Tempo(new),
        rig.machine.transport(),
        now,
        rig.waiting(),
    );
    for _ in 0..3 {
        rig.step(&[]);
    }
    assert!((stopped_beat(&rig) - 4.5).abs() < 1e-9);
}

/// A second before the song's start is two beats before it at 120 bpm.
#[test]
fn a_time_before_the_start_is_a_beat_before_it() {
    let mut rig = Rig::of(CODE, song(), None);
    rig.step(&[SourceEvent::Locate {
        position: Position::Time(Seconds::new(-1.0)),
    }]);
    rig.step(&[]);
    rig.step(&[]);
    assert!((stopped_beat(&rig) + 2.0).abs() < 1e-9);
}

/// The source says it stops where it stands, behind where the transport has got to.
#[test]
fn a_stop_of_a_time_source_goes_to_where_it_stands() {
    let mut rig = Rig::of(CODE, song(), None);
    let tape = Tape::play(&rig, 0.0, 1.25);
    tape.roll(&mut rig, 100);
    let stop = SourceEvent::Stop {
        at: rig.instant(),
        position: Some(Position::Time(Seconds::new(0.9))),
    };
    rig.step(&[stop]);
    for _ in 0..CORRECTION + 3 {
        rig.step(&[]);
    }
    assert!((stopped_beat(&rig) - 1.8).abs() < 1e-9);
    // Stopped, it has the app's map at its own speed.
    assert_eq!(published(&rig), &song());
}

/// The blocks a transport following `tape` rolls on for after its last reading, at the step
/// that stops it. The source is lost 50 ms after that reading.
fn lose(rig: &mut Rig, tape: &Tape) -> u64 {
    tape.roll(rig, 200);
    let last = rig.time() - BLOCK as f64 / 48_000.0;
    let lost = SourceEvent::Lost {
        at: at(last + 0.05),
    };
    rig.step(&[lost]);
    let mut blocks = 1;
    while rig.follower.status().following != Following::Armed {
        rig.step(&[]);
        blocks += 1;
        assert!(blocks < 100);
    }
    blocks
}

/// The freewheel is 0.25 s from the loss. The frame a step's commands go on is heard 40 ms
/// after the step, so the step 26 blocks after the last reading (50 ms + 250 ms - 40 ms)
/// stops the transport, and it goes back to the last time the source stated.
#[test]
fn the_freewheel_of_a_time_code_stops_and_goes_back() {
    let mut rig = Rig::of(CODE, song(), None);
    let tape = Tape::play(&rig, 0.0, 1.0);
    let blocks = lose(&mut rig, &tape);
    assert!((26..=27).contains(&blocks), "{blocks}");
    rig.step(&[]);
    rig.step(&[]);
    // Its 200th reading stated 1.99 s, which is beat 3.98.
    assert!((stopped_beat(&rig) - 3.98).abs() < 1e-9);
}

/// A time is stated only while the source plays, so a reading starts the transport again.
#[test]
fn a_time_reading_after_the_freewheel_starts_again() {
    let mut rig = Rig::of(CODE, song(), None);
    let tape = Tape::play(&rig, 0.0, 1.0);
    lose(&mut rig, &tape);
    rig.step(&[]);
    rig.step(&[]);
    tape.roll(&mut rig, 3);
    assert!(rig.playing());
    assert_eq!(rig.follower.status().following, Following::Rolling);
    assert!(tape.behind(&rig, &song(), Frame::new(rig.now)).abs() < 1e-4);
}

#[test]
fn a_locate_after_the_freewheel_moves_the_transport() {
    let mut rig = Rig::of(CODE, song(), None);
    let tape = Tape::play(&rig, 0.0, 1.0);
    lose(&mut rig, &tape);
    rig.step(&[]);
    rig.step(&[]);
    rig.step(&[SourceEvent::Locate {
        position: Position::Time(Seconds::new(5.0)),
    }]);
    rig.step(&[]);
    rig.step(&[]);
    assert!((stopped_beat(&rig) - 7.0).abs() < 1e-9);
    assert_eq!(rig.follower.status().following, Following::Armed);
}

/// A pause and a continue at the same place, with no locate: a clip goes on where the app's
/// map puts that place, not where it was paused.
#[test]
fn a_time_code_continued_where_it_paused_is_at_the_songs_time() {
    let mut rig = Rig::of(CODE, song(), None);
    let tape = Tape::play(&rig, 0.0, 1.05);
    tape.roll(&mut rig, 1_000);
    let seconds = |rig: &Rig, beat: f64| published(rig).seconds_at(Beat::new(beat)).get();
    // Played at the tape's speed, the first beats took less than the song gives them.
    let song_seconds = song().seconds_at(Beat::new(8.0)).get();
    assert!(seconds(&rig, 8.0) < song_seconds - 0.1);
    let at = tape.time(rig.time());
    let stop = SourceEvent::Stop {
        at: rig.instant(),
        position: Some(Position::Time(Seconds::new(at))),
    };
    rig.step(&[stop]);
    for _ in 0..20 {
        rig.step(&[]);
    }
    let paused = stopped_beat(&rig);
    assert_eq!(published(&rig), &song());
    let tape = Tape::play(&rig, at, 1.0);
    let start = SourceEvent::Start {
        at: rig.instant(),
        position: Position::Time(Seconds::new(at)),
    };
    rig.step(&[start, tape.reading(&rig)]);
    tape.roll(&mut rig, 10);
    assert!(rig.playing());
    assert!(rig.beat_at(Frame::new(rig.now)) - paused < 1.0);
    assert!((seconds(&rig, 8.0) - song_seconds).abs() < 1e-6);
}
