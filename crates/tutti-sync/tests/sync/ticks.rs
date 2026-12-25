use crate::common::{PERIOD, at, clock_period, feed, locked};
use crate::random::Random;
use core::time::Duration;
use tutti_sync::tutti_ump::Instant;
use tutti_sync::{TickCounts, TickSettings, TickState, Ticks};

/// The period in seconds.
fn period(clock: &Ticks) -> f64 {
    clock.period().unwrap().get()
}

/// Asserts that the clock reads tick `n` of the clean train on its arrival.
fn assert_on(clock: &Ticks, n: u32) {
    let position = clock.position(at(f64::from(n) * PERIOD)).unwrap();
    assert!((position - f64::from(n)).abs() < 1e-3, "{position} for {n}");
}

/// Two ticks seed, and each of the next 24 is within a quarter period: the 26th locks, 25
/// periods after the first.
#[test]
fn a_clean_train_locks_after_a_quarter_note_of_clocks() {
    let mut clock = Ticks::new(TickSettings::MIDI_CLOCK);
    assert_eq!(clock.tick(at(0.0)), TickState::Seeding);
    assert_eq!(clock.position(at(0.0)), None);
    assert_eq!(clock.deadline(), None);
    for n in 1..25 {
        assert_eq!(clock.tick(at(f64::from(n) * PERIOD)), TickState::Acquiring);
    }
    assert_eq!(clock.tick(at(25.0 * PERIOD)), TickState::Locked);
    assert_eq!(clock.index(), Some(25));
    assert!((period(&clock) - PERIOD).abs() < 1e-6);
    let between = clock.position(at(25.5 * PERIOD)).unwrap();
    assert!((between - 25.5).abs() < 1e-3, "{between}");
    assert_eq!(clock.counts(), TickCounts::default());
}

#[test]
fn a_removed_clock_is_counted_when_the_next_but_one_shows_the_same_shift() {
    let mut clock = locked(48);
    // Clock 48 never arrives.
    assert_eq!(clock.tick(at(49.0 * PERIOD)), TickState::Locked);
    assert_eq!(clock.counts().outliers, 1);
    assert_eq!(clock.counts().missed, 0);
    assert_eq!(clock.index(), Some(48));
    assert_eq!(clock.tick(at(50.0 * PERIOD)), TickState::Locked);
    assert_eq!(clock.counts().missed, 1);
    assert_eq!(clock.index(), Some(50));
    assert_on(&clock, 50);
}

/// Told how many are missing, the next tick is taken at once.
#[test]
fn skipped_clocks_are_counted_before_the_next_one() {
    let mut clock = locked(48);
    clock.skip(2);
    assert_eq!(clock.tick(at(50.0 * PERIOD)), TickState::Locked);
    assert_eq!((clock.counts().missed, clock.counts().outliers), (2, 0));
    assert_eq!(clock.index(), Some(50));
    assert_on(&clock, 50);
}

#[test]
fn two_clocks_removed_together_are_both_counted() {
    let mut clock = locked(48);
    feed(&mut clock, 50..52);
    assert_eq!(clock.counts().missed, 2);
    assert_eq!(clock.index(), Some(51));
    assert_on(&clock, 51);
}

#[test]
fn a_clock_a_period_late_is_not_taken_for_a_missed_one() {
    let mut clock = locked(48);
    // Clock 48 comes with clock 49.
    clock.tick(at(49.0 * PERIOD));
    clock.tick(at(49.0 * PERIOD + 1e-6));
    assert_eq!(
        clock.counts(),
        TickCounts {
            outliers: 1,
            ..TickCounts::default()
        }
    );
    assert_eq!(clock.index(), Some(49));
    assert_on(&clock, 49);
}

/// Four clocks delivered together after a stall: none is missed, and their spacing is not
/// taken for a period.
#[test]
fn a_burst_after_a_stall_keeps_the_count_and_the_period() {
    let mut clock = locked(48);
    for late in 0..4 {
        clock.tick(at(51.0 * PERIOD + f64::from(late) * 1e-6));
    }
    assert_eq!(clock.counts().reseeds, 0);
    assert_eq!(clock.counts().missed, 0);
    assert_eq!(clock.index(), Some(51));
    assert!((period(&clock) - PERIOD).abs() < 1e-6);
    feed(&mut clock, 52..54);
    assert_on(&clock, 53);
}

/// From 120 to 60 bpm the ticks are 1, 2 and 3 periods behind: no shift repeats, and the
/// third starts the loop again from the last two.
#[test]
fn a_tempo_halved_starts_the_loop_again() {
    let mut clock = locked(48);
    let from = 47.0 * PERIOD;
    let mut slow = |n: u32| clock.tick(at(from + f64::from(n) * 2.0 * PERIOD));
    assert_eq!(slow(1), TickState::Locked);
    assert_eq!(slow(2), TickState::Locked);
    assert_eq!(slow(3), TickState::Acquiring);
    assert_eq!(clock.counts().reseeds, 1);
    assert_eq!(clock.counts().missed, 0);
    assert_eq!(clock.index(), Some(50));
    assert!((period(&clock) - 2.0 * PERIOD).abs() < 1e-6);
    let position = clock.position(at(from + 6.0 * PERIOD)).unwrap();
    assert!((position - 50.0).abs() < 1e-3, "{position}");
}

/// A source that moves its phase by 0.65 of a period is as far off on each tick after, but by
/// no whole number of periods: nothing was missed, and the third starts the loop again.
#[test]
fn a_moved_phase_is_not_counted_as_a_missed_clock() {
    let mut clock = locked(48);
    for n in 48..51 {
        clock.tick(at((f64::from(n) + 0.65) * PERIOD));
    }
    assert_eq!(clock.counts().missed, 0);
    assert_eq!(clock.counts().reseeds, 1);
    assert_eq!(clock.index(), Some(50));
    let position = clock.position(at(50.65 * PERIOD)).unwrap();
    assert!((position - 50.0).abs() < 1e-3, "{position}");
}

/// Ticks 1.6 periods apart are 0.6 and then 1.2 periods behind. The second is near a whole
/// period, but not off by what the first was: the tempo changed and nothing was missed.
#[test]
fn a_slowdown_is_not_counted_as_a_missed_clock() {
    let mut clock = locked(48);
    for n in 1..4 {
        clock.tick(at((47.0 + 1.6 * f64::from(n)) * PERIOD));
    }
    assert_eq!(clock.counts().missed, 0);
    assert_eq!(clock.counts().reseeds, 1);
    assert_eq!(clock.index(), Some(50));
    assert!((period(&clock) - 1.6 * PERIOD).abs() < 1e-6);
}

/// Ticks `period` apart after the 48 clean ones, until `clock` leaves `Locked` or `ticks`
/// have passed. Returns the tick it left on, counted from 1.
fn leaves_lock(clock: &mut Ticks, period: f64, ticks: u32) -> Option<u32> {
    (1..=ticks)
        .find(|n| clock.tick(at(47.0 * PERIOD + f64::from(*n) * period)) != TickState::Locked)
}

#[test]
fn a_change_of_tempo_widens_the_loop_until_it_locks_again() {
    let mut clock = locked(48);
    let faster = clock_period(130.0);
    // Each residual is about `n * (PERIOD - faster)`: 1.6 ms a tick, past 1 ms from the first.
    assert_eq!(leaves_lock(&mut clock, faster, 24), Some(4));
    assert_eq!(clock.state(), TickState::Relocking);
    for n in 5..60 {
        clock.tick(at(47.0 * PERIOD + f64::from(n) * faster));
    }
    assert_eq!(clock.state(), TickState::Locked);
    assert!((period(&clock) - faster).abs() < 1e-5);
    assert_eq!(clock.index(), Some(47 + 59));
}

/// Clean ticks whose tempo rises by `rate` bpm a second from 120: whether the loop ever
/// leaves `Locked` in ten seconds.
fn widens_on_a_ramp(rate: f64) -> bool {
    let mut clock = locked(48);
    let mut time = 47.0 * PERIOD;
    (0..600).any(|_| {
        let bpm = 120.0 + rate * (time - 47.0 * PERIOD);
        time += clock_period(bpm);
        clock.tick(at(time)) != TickState::Locked
    })
}

/// A ramp is followed `dT / c` behind: 0.84 ms at 1 bpm a second, under twice the 0.5 ms
/// floor, and 3.4 ms at 4 bpm a second, over it.
#[test]
fn a_gentle_ramp_stays_narrow_and_a_steep_one_widens() {
    assert!(!widens_on_a_ramp(1.0));
    assert!(widens_on_a_ramp(4.0));
}

/// A ramp of 4 bpm a second lags 3.4 ms. Under arrivals jittered by 1 ms, whose deviation is
/// 1 ms whatever the lag, that is past twice the deviation, and the loop widens.
#[test]
fn a_steep_ramp_widens_the_loop_under_jitter_too() {
    for seed_clocks in [100, 1_000, 10_000] {
        let mut clock = Ticks::new(TickSettings::MIDI_CLOCK);
        let mut random = Random::new();
        let mut time = 1.0;
        for _ in 0..seed_clocks {
            time += PERIOD;
            clock.tick(at(time + random.jitter(1e-3)));
        }
        let from = time;
        let widened = (0..480).any(|_| {
            time += clock_period(120.0 + 4.0 * (time - from));
            clock.tick(at(time + random.jitter(1e-3))) == TickState::Relocking
        });
        assert!(widened, "after {seed_clocks} clocks");
    }
}

/// Arrivals jittered by 1 ms. Four residuals in a row past twice their deviation, of one
/// sign, come from noise alone about once in a million clocks, so 100 000 clocks, 35
/// minutes at 120 bpm, widen the loop once at most, and it locks again within a second. None
/// is taken for missed or stray.
#[test]
fn jitter_alone_hardly_ever_widens_the_loop() {
    let mut clock = Ticks::new(TickSettings::MIDI_CLOCK);
    let mut random = Random::new();
    let mut widened = 0;
    let mut wide_for = 0;
    for n in 0..100_000 {
        let state = clock.tick(at(1.0 + f64::from(n) * PERIOD + random.jitter(1e-3)));
        if n > 100 {
            if state == TickState::Locked {
                wide_for = 0;
            } else {
                assert_eq!(state, TickState::Relocking, "clock {n}");
                widened += u32::from(wide_for == 0);
                wide_for += 1;
                assert!(wide_for <= 48, "clock {n}");
            }
        }
    }
    assert!(widened <= 1, "{widened}");
    assert_eq!(clock.counts(), TickCounts::default());
}

/// Four periods of silence, or 100 ms: 100 ms at 120 bpm, four 1/12 s periods at 30 bpm.
#[test]
fn silence_loses_the_source_on_the_deadline() {
    for (bpm, silence) in [(120.0, 100_000), (30.0, 333_333)] {
        let mut clock = Ticks::new(TickSettings::MIDI_CLOCK);
        let tick = clock_period(bpm);
        for n in 0..48 {
            clock.tick(at(f64::from(n) * tick));
        }
        let deadline = clock.deadline().unwrap();
        let silent = deadline.duration_since(at(47.0 * tick)).as_micros();
        assert!(silent.abs_diff(silence) <= 2, "{silent} us at {bpm}");

        let before = Instant::from_micros(deadline.as_micros() - 1);
        assert!(!clock.clone().on_timeout(before));
        assert_eq!(clock.clone().tick(before), TickState::Locked);
        assert_eq!(clock.clone().tick(deadline), TickState::Seeding);
        assert!(clock.on_timeout(deadline));
        assert_eq!(clock.state(), TickState::Seeding);
        assert_eq!(clock.deadline(), None);
        assert!(!clock.on_timeout(deadline + Duration::from_secs(1)));
    }
}

/// Clocks 48 to 479 never arrive. The second one back is a period after the first, and the ten
/// seconds are counted at the old period.
#[test]
fn a_source_that_returns_is_counted_on() {
    let mut clock = locked(48);
    assert!(clock.on_timeout(at(5.0)));
    assert_eq!(clock.tick(at(480.0 * PERIOD)), TickState::Seeding);
    assert_eq!(clock.position(at(480.0 * PERIOD)), None);
    assert_eq!(clock.tick(at(481.0 * PERIOD)), TickState::Acquiring);
    assert_eq!(clock.index(), Some(481));
    assert_on(&clock, 481);
    assert_eq!(clock.counts().missed, 432);
    feed(&mut clock, 482..520);
    assert_eq!(clock.state(), TickState::Locked);
    assert_on(&clock, 519);
}

/// A stall of 300 ms, then the fifteen clocks of it delivered together: they are counted once.
#[test]
fn clocks_delivered_together_after_a_silence_are_counted_once() {
    let mut clock = locked(48);
    let delivery = 62.0 * PERIOD;
    for late in 0..15 {
        clock.tick(at(delivery + f64::from(late) * 1e-6));
    }
    assert_eq!(clock.index(), Some(62));
    feed(&mut clock, 63..66);
    assert_eq!(clock.index(), Some(65));
    assert_on(&clock, 65);
    assert_eq!(clock.counts().missed, 0);
}

#[test]
fn a_silence_too_long_to_count_saturates() {
    let mut clock = locked(48);
    clock.tick(Instant::from_micros(u64::MAX - 1_000_000));
    clock.tick(Instant::from_micros(u64::MAX));
    assert!(clock.index().unwrap() > 800_000_000_000_000);
}

/// A source that sets its phase anew, here by 0.6 of a period: anchored, that arrival is on its
/// grid, and the ticks after it are on theirs.
#[test]
fn an_anchored_tick_takes_the_phase_and_keeps_the_period() {
    let mut clock = locked(48);
    let start = 47.6 * PERIOD;
    assert_eq!(clock.anchor(at(start)), TickState::Acquiring);
    assert_eq!(clock.index(), Some(48));
    assert!((period(&clock) - PERIOD).abs() < 1e-6);
    let position = clock.position(at(start)).unwrap();
    assert!((position - 48.0).abs() < 1e-3, "{position}");
    for n in 1..30 {
        clock.tick(at(start + f64::from(n) * PERIOD));
    }
    assert_eq!(clock.state(), TickState::Locked);
    assert_eq!(clock.index(), Some(77));
    assert_eq!(clock.counts(), TickCounts::default());
}

#[test]
fn an_anchored_tick_after_a_silence_has_the_old_period_at_once() {
    let mut clock = locked(48);
    assert_eq!(clock.anchor(at(100.0)), TickState::Acquiring);
    assert!((period(&clock) - PERIOD).abs() < 1e-6);
    assert_eq!(clock.index(), Some(48));
    let next = clock.position(at(100.0 + PERIOD)).unwrap();
    assert!((next - 49.0).abs() < 1e-3, "{next}");
}

#[test]
fn an_anchored_tick_without_a_period_is_a_tick() {
    let mut clock = Ticks::new(TickSettings::MIDI_CLOCK);
    assert_eq!(clock.anchor(at(1.0)), TickState::Seeding);
    assert_eq!(clock.anchor(at(1.0 + PERIOD)), TickState::Acquiring);
    assert_eq!(clock.index(), Some(1));
}

/// Two arrivals together, or longer apart than 200 ms, are no period.
#[test]
fn only_a_possible_period_seeds_the_loop() {
    for apart in [0.0, 0.001, 0.21, 600.0] {
        let mut clock = Ticks::new(TickSettings::MIDI_CLOCK);
        clock.tick(at(1.0));
        assert_eq!(clock.tick(at(1.0 + apart)), TickState::Seeding, "{apart}");
        // The later of the two is the first of the next pair.
        assert_eq!(clock.tick(at(1.0 + apart + PERIOD)), TickState::Acquiring);
        assert!((period(&clock) - PERIOD).abs() < 1e-6, "{apart}");
    }
    for apart in [0.002, 0.2] {
        let mut clock = Ticks::new(TickSettings::MIDI_CLOCK);
        clock.tick(at(1.0));
        assert_eq!(clock.tick(at(1.0 + apart)), TickState::Acquiring, "{apart}");
    }
}

/// Quarter Frames of 29.97 frames a second, 400.4 frames of 48 kHz apart, each stamped on the
/// first frame at or after its time: a stamp is up to `late` behind.
///
/// A least-squares line through `n` such stamps has its slope out by at most `late` times the
/// sum of the slope's positive weights, `(i - (n+1)/2) / (n(n^2-1)/12)`, and its place at the
/// last out by at most `late` times the sum of the place's, `(6i - 2(n+1)) / (n(n+1))`, which
/// rises from 1 towards 4/3.
#[test]
fn the_first_quarter_frames_give_the_period_of_a_fitted_line() {
    let period = 1001.0 / 120_000.0;
    let late = 1.0 / 48_000.0 + 1e-6;
    let stamp = |time: f64| at((time * 48_000.0).ceil() / 48_000.0);
    // Starts at each fifth of a frame: the stamps' pattern repeats every five ticks.
    for start in 0..5 {
        let start = 1.0 + f64::from(start) / 240_000.0;
        let mut ticks = Ticks::new(TickSettings::MTC);
        ticks.tick(stamp(start));
        for n in 2..=16_u32 {
            let time = start + f64::from(n - 1) * period;
            ticks.tick(stamp(time));
            let count = f64::from(n);
            let positive = |weight: &dyn Fn(f64) -> f64| {
                (1..=n).map(|i| weight(f64::from(i)).max(0.0)).sum::<f64>()
            };
            let slope =
                positive(&|i| (i - (count + 1.0) / 2.0) / (count * (count * count - 1.0) / 12.0));
            let place = positive(&|i| (6.0 * i - 2.0 * (count + 1.0)) / (count * (count + 1.0)));

            let found = ticks.period().unwrap().get();
            assert!(
                (found - period).abs() <= slope * late,
                "tick {n}: period {found}"
            );
            let arrival = stamp(time);
            let position = ticks.position(arrival).unwrap();
            let truth = f64::from(n - 1)
                + (arrival.duration_since(stamp(start)).as_secs_f64()
                    + (stamp(start).duration_since(at(0.0)).as_secs_f64() - start)
                    - f64::from(n - 1) * period)
                    / period;
            assert!(
                ((position - truth) * period).abs() <= place * late,
                "tick {n}: {position} for {truth}"
            );
        }
    }
}
