use crate::common::{at, clock_period};
use assert_no_alloc::{AllocDisabler, assert_no_alloc};
use tutti_sync::tutti_units::{Beat, Bpm, PlaybackRate, Seconds};
use tutti_sync::{FollowSettings, Follower, Position, Reading, SourceEvent, TickSettings, Ticks};

#[global_allocator]
static ALLOCATOR: AllocDisabler = AllocDisabler;

/// Every path of the input: seeding, lock, a missed tick, a late one, a burst, a new tempo,
/// silence and the readings.
#[test]
fn following_ticks_does_not_allocate() {
    let period = clock_period(120.0);
    assert_no_alloc(|| {
        let mut clock = Ticks::new(TickSettings::MIDI_CLOCK);
        let mut give = |periods: f64| {
            let time = at(periods * period);
            clock.tick(time);
            core::hint::black_box((clock.position(time), clock.deadline(), clock.counts()));
        };
        for n in 0..48 {
            give(f64::from(n));
        }
        for n in [
            49.0, 50.0, 52.0, 52.0, 55.0, 55.0, 55.0, 57.0, 59.0, 61.0, 61.9, 62.8,
        ] {
            give(n);
        }
        clock.on_timeout(at(10.0));
        clock.tick(at(10.0));
        clock.tick(at(10.0 + period));
        clock.anchor(at(10.0 + 2.5 * period));
    });
}

/// The events of a source, each of them, into a follower.
#[test]
fn taking_events_does_not_allocate() {
    let at = at(1.0);
    let beat = Beat::new(2.0);
    assert_no_alloc(|| {
        let mut follower = Follower::new(FollowSettings::MIDI_CLOCK);
        for event in [
            SourceEvent::Start {
                at,
                position: Position::Song(beat),
            },
            SourceEvent::Timing {
                at,
                reading: Reading::Song {
                    beat: Some(beat),
                    tempo: Bpm::new(120.0),
                },
                locked: true,
            },
            SourceEvent::Lost { at },
            SourceEvent::Stop {
                at,
                position: Some(Position::Song(beat)),
            },
            SourceEvent::Locate {
                position: Position::Song(beat),
            },
            SourceEvent::Start {
                at,
                position: Position::Time(Seconds::new(1.0)),
            },
            SourceEvent::Timing {
                at,
                reading: Reading::Time {
                    time: Some(Seconds::new(1.0)),
                    speed: Some(PlaybackRate::UNITY),
                },
                locked: true,
            },
            SourceEvent::Stop {
                at,
                position: Some(Position::Time(Seconds::new(1.0))),
            },
        ] {
            follower.source(event);
        }
        core::hint::black_box((follower.status(), follower.deadline()));
    });
}
