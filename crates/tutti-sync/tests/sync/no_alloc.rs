use crate::common::{at, clock_period, hz, seconds};
use assert_no_alloc::{AllocDisabler, assert_no_alloc};
use tutti_sync::{DelayLockedLoop, TickSettings, Ticks};

#[global_allocator]
static ALLOCATOR: AllocDisabler = AllocDisabler;

#[test]
fn the_loop_does_not_allocate() {
    let period = clock_period(120.0);
    assert_no_alloc(|| {
        let mut filter = DelayLockedLoop::new(hz(2.0), at(0.0), seconds(period)).unwrap();
        for n in 1..100 {
            filter.tick(at(f64::from(n) * period));
            core::hint::black_box(filter.phase(at(f64::from(n) * period)));
        }
        filter.set_bandwidth(hz(0.5));
        core::hint::black_box(filter.period());
    });
}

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
        clock.expire(at(10.0));
    });
}
