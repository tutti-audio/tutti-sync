//! The part of the tempo map already played stays as it was: whatever is placed by the seconds
//! since a beat does not move.

use crate::random::Random;
use crate::rig::{BLOCK, Rig, Source, bpm};
use tutti_sync::tutti_timeline::tutti_tempo::{TempoMap, TempoPoint};
use tutti_sync::tutti_timeline::{LoopRegion, PlayState};
use tutti_sync::tutti_units::{Beat, Frame, PlaybackRate, Seconds};
use tutti_sync::{AppTransport, FollowSettings, Position, Reading, SourceEvent};

/// The beats the transport has played since it was last moved or stopped, each with its frame.
#[derive(Default)]
struct Played {
    beats: Vec<(u64, Beat)>,
    jumps: u64,
}

impl Played {
    /// Takes note of where the transport is, and asserts that the map in force says as much
    /// time passed since every beat noted before as did.
    fn check(&mut self, rig: &Rig) {
        let now = Frame::new(rig.now);
        let transport = rig.machine.transport().at(now);
        let position = transport.position_at(now);
        if position.state != PlayState::Playing || position.jumps.get() != self.jumps {
            self.beats.clear();
            self.jumps = position.jumps.get();
        }
        if position.state != PlayState::Playing {
            return;
        }
        let map = transport.tempo_map();
        let here = map.seconds_at(position.beat).get();
        for &(frame, beat) in self.beats.iter().step_by(7) {
            let by_map = here - map.seconds_at(beat).get();
            let real = (rig.now - frame) as f64 / 48_000.0;
            // A tenth of a frame.
            assert!(
                (by_map - real).abs() < 2e-6,
                "block {}: since beat {} the map says {by_map} s of {real} s",
                rig.now / BLOCK,
                beat.get(),
            );
        }
        self.beats.push((rig.now, position.beat));
    }
}

/// A clock whose tempo wanders, with readings that arrive unevenly, that locates, stops and
/// starts.
#[test]
fn a_clock_moves_nothing_already_played() {
    let mut random = Random::new();
    let mut rig = Rig::new(FollowSettings::MIDI_CLOCK);
    let mut source = Source::new(0.0, 150.0);
    let mut played = Played::default();
    rig.start(&mut source);
    let mut longest = 0;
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
        longest = longest.max(played.beats.len());
    }
    assert!(rig.follower.status().slips >= 2);
    // Long stretches were compared, over many corrections.
    assert!(longest > 1_000, "{longest}");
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
    let mut rig = Rig::of(FollowSettings::TIME_CODE, song.clone(), None);
    let mut played = Played::default();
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
fn the_app_is_what_the_follower_was_told() {
    let app = AppTransport {
        tempo_map: TempoMap::constant(bpm(100.0)),
        loop_region: LoopRegion::new(Beat::ZERO, Beat::new(4.0)),
    };
    let mut rig = Rig::new(FollowSettings::MIDI_CLOCK);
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
