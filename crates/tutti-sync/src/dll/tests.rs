use super::DelayLockedLoop;
use core::f64::consts::{PI, SQRT_2};
use tutti_midi1::Instant;
use tutti_units::{PositiveHz, Seconds};

#[path = "../../tests/sync/random.rs"]
mod random;
use random::Random;

fn hz(hz: f64) -> PositiveHz {
    PositiveHz::new(hz).unwrap()
}

/// The instant `seconds` after the origin, to the microsecond.
fn at(seconds: f64) -> Instant {
    Instant::from_micros((seconds * 1e6).round() as u64)
}

fn seconds(seconds: f64) -> Seconds {
    Seconds::new(seconds)
}

/// The spacing of MIDI Timing Clocks at `bpm`: 24 to a quarter note.
fn clock_period(bpm: f64) -> f64 {
    60.0 / bpm / 24.0
}

/// Far enough from the origin that a jittered first tick is still after it.
const START: f64 = 1.0;

/// `b` and `c` of the loop of bandwidth `b_hz` over ticks `period` apart.
fn coefficients(b_hz: f64, period: f64) -> (f64, f64) {
    let omega = 2.0 * PI * b_hz * period;
    (SQRT_2 * omega, omega * omega)
}

/// The variance, for white input of variance 1, of the output of
/// `(b1 z + b2) / (z^2 + a1 z + a2)`.
fn noise_gain(b1: f64, b2: f64, a1: f64, a2: f64) -> f64 {
    ((b1 * b1 + b2 * b2) * (1.0 + a2) - 2.0 * a1 * b1 * b2)
        / ((1.0 - a2) * (1.0 + a2 - a1) * (1.0 + a2 + a1))
}

fn deviation(values: &[f64]) -> f64 {
    let mean = values.iter().sum::<f64>() / values.len() as f64;
    (values.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / values.len() as f64).sqrt()
}

fn assert_within(value: f64, expected: f64, part: f64, what: &str) {
    assert!(
        (value - expected).abs() <= part * expected,
        "{what}: {value}, expected {expected}"
    );
}

/// Arrival jitter of 1 ms: the filtered phase and the tempo deviate as the loop's two
/// transfer functions say, `(b z + c - b) / A(z)` to the predicted time and
/// `c (z - 1) / A(z)` to the period, `A(z) = z^2 + (b - 2) z + 1 - b + c`.
#[test]
fn jitter_is_reduced_by_the_noise_gain_of_the_loop() {
    // Tempo, bandwidth, phase deviation in ms and tempo deviation in bpm.
    let figures = [
        (40.0, 0.5, 0.49, 0.04),
        (120.0, 0.5, 0.27, 0.06),
        (120.0, 2.0, 0.58, 0.56),
        (240.0, 0.5, 0.19, 0.08),
    ];
    let jitter = 1e-3;
    for (bpm, bandwidth, phase_ms, tempo_bpm) in figures {
        let period = clock_period(bpm);
        let mut random = Random::new();
        let mut arrival = |n: u32| {
            let noise = random.jitter(jitter);
            (at(START + f64::from(n) * period + noise), noise)
        };
        let first = arrival(0).0;
        let mut filter = DelayLockedLoop::new(hz(bandwidth), first, seconds(period)).unwrap();

        let mut phase = Vec::new();
        let mut tempo = Vec::new();
        for n in 1..200_000 {
            let (time, noise) = arrival(n);
            let residual = filter.tick(time).get();
            if n > 1_000 {
                // The predicted time, less the time without jitter.
                phase.push(noise - residual);
                tempo.push(60.0 / (24.0 * filter.period().get()));
            }
        }

        let (b, c) = coefficients(bandwidth, period);
        let (a1, a2) = (b - 2.0, 1.0 - b + c);
        let phase_gain = noise_gain(b, c - b, a1, a2).sqrt();
        let period_gain = noise_gain(c, -c, a1, a2).sqrt();
        let what = format!("{bpm} bpm, {bandwidth} Hz");
        assert_within(deviation(&phase), phase_gain * jitter, 0.03, &what);
        assert_within(
            deviation(&tempo),
            period_gain * jitter / period * bpm,
            0.03,
            &what,
        );
        // The same figures to the two places a reader would quote.
        assert!((deviation(&phase) * 1e3 - phase_ms).abs() < 0.01, "{what}");
        assert!((deviation(&tempo) - tempo_bpm).abs() < 0.01, "{what}");
    }
}

/// A period that grows by `dT` each tick is followed with a constant residual of `dT / c`.
#[test]
fn a_ramp_is_followed_with_a_lag_of_the_period_change_over_c() {
    let period = clock_period(120.0);
    // 1 bpm a second at 120 bpm: the period changes by 2.5 / 120^2 s for each bpm, and
    // one tick is `period` seconds.
    let change = 2.5 / (120.0 * 120.0) * period;
    for (bandwidth, lag_ms) in [(0.5, 0.84), (2.0, 0.05)] {
        let tick = |n: u32| {
            let n = f64::from(n);
            at(n * period + change * n * (n - 1.0) / 2.0)
        };
        let mut filter = DelayLockedLoop::new(hz(bandwidth), tick(0), seconds(period)).unwrap();
        let mut residual = 0.0;
        for n in 1..=240 {
            residual = filter.tick(tick(n)).get();
        }
        let (_, c) = coefficients(bandwidth, period);
        assert!(
            (residual - change / c).abs() < 2e-6,
            "{bandwidth} Hz: {residual}, expected {}",
            change / c
        );
        assert!((residual * 1e3 - lag_ms).abs() < 0.01, "{bandwidth} Hz");
    }
}

/// A step of the tempo by 1 %. In continuous time, with `a = 2 pi B / sqrt 2`, the phase
/// error is `step / a * e^(-at) sin at`, which peaks at `at = pi/4`, and the period error is
/// `step * e^(-at) (cos at + sin at)`, under a tenth of the step from `at = 1.87`.
#[test]
fn a_tempo_step_is_taken_in_under_a_second_at_half_a_hertz() {
    let period = clock_period(120.0);
    let stepped = clock_period(121.2);
    let step_at = 100.0 * period;
    let mut filter = DelayLockedLoop::new(hz(0.5), at(0.0), seconds(period)).unwrap();
    for n in 1..=100 {
        filter.tick(at(f64::from(n) * period));
    }

    let a = 2.0 * PI * 0.5 / SQRT_2;
    let change = (period - stepped) / period;
    let expected_peak = change / a * (-PI / 4.0).exp() * (PI / 4.0).sin();
    let mut peak: f64 = 0.0;
    for n in 1..300 {
        let time = step_at + f64::from(n) * stepped;
        peak = peak.max(filter.tick(at(time)).get().abs());
        let tempo = 60.0 / (24.0 * filter.period().get());
        let off = (tempo - 121.2).abs() / 121.2;
        let since = time - step_at;
        if since > 0.9 {
            assert!(off < 0.001, "{off} at {since} s");
        }
        if (0.5..0.7).contains(&since) {
            assert!(off > 0.001, "{off} already at {since} s");
        }
    }
    assert_within(peak, expected_peak, 0.05, "peak phase error");
    assert!((peak * 1e3 - 1.5).abs() < 0.05, "{peak}");
}

/// 2 Hz over ticks 125 ms apart is `w = 1.57`, past the `sqrt 2` at which the loop with
/// those coefficients grows any error for ever.
#[test]
fn a_bandwidth_wide_for_the_period_is_narrowed_and_stays_stable() {
    let period = clock_period(20.0);
    let mut filter = DelayLockedLoop::new(hz(2.0), at(0.0), seconds(period)).unwrap();
    let late = filter.tick(at(period + 0.005)).get();
    assert!((late - 0.005).abs() < 2e-6);
    let mut residual = late;
    for n in 2..100 {
        residual = filter.tick(at(f64::from(n) * period)).get();
    }
    assert!(residual.abs() < 2e-6, "{residual}");
}

#[test]
fn a_period_that_is_not_one_is_refused() {
    for period in [0.0, -0.02, f64::NAN, f64::INFINITY] {
        assert!(DelayLockedLoop::new(hz(0.5), at(0.0), seconds(period)).is_none());
    }
}

/// The filtered time of the latest tick is phase 0 and the predicted next one phase 1.
#[test]
fn phase_runs_from_the_latest_tick_to_the_next() {
    let mut filter = DelayLockedLoop::new(hz(0.5), at(1.0), seconds(0.02)).unwrap();
    filter.tick(at(1.02));
    for (time, phase) in [(1.02, 0.0), (1.025, 0.25), (1.04, 1.0), (1.05, 1.5)] {
        assert!((filter.phase(at(time)) - phase).abs() < 1e-9, "{time}");
    }
    assert!((filter.phase(at(1.015)) + 0.25).abs() < 1e-9);
}

/// The least-squares straight line through `times`, the `i`th at `i`: its place at the last and
/// its slope.
fn line(times: &[f64]) -> (f64, f64) {
    let n = times.len() as f64;
    let mean_i = (n - 1.0) / 2.0;
    let mean_t = times.iter().sum::<f64>() / n;
    let (mut cross, mut square) = (0.0, 0.0);
    for (i, t) in times.iter().enumerate() {
        let from = i as f64 - mean_i;
        cross += from * (t - mean_t);
        square += from * from;
    }
    let slope = cross / square;
    (mean_t + slope * (n - 1.0 - mean_i), slope)
}

/// Until the bandwidth's gains are the larger, the loop is the least-squares line through every
/// tick: at 0.5 Hz over clocks at 120 bpm, past thirty of them.
#[test]
fn the_first_ticks_are_fitted_with_a_line() {
    let period = clock_period(120.0);
    let mut random = Random::new();
    let stamps: Vec<Instant> = (0..30)
        .map(|n| at(START + f64::from(n) * period + random.jitter(1e-3)))
        .collect();
    let times: Vec<f64> = stamps
        .iter()
        .map(|stamp| stamp.duration_since(stamps[0]).as_secs_f64())
        .collect();
    let apart = seconds(times[1]);
    let mut filter = DelayLockedLoop::new(hz(0.5), stamps[0], apart).unwrap();
    for n in 2..=stamps.len() {
        filter.tick(stamps[n - 1]);
        let (place, slope) = line(&times[..n]);
        assert!((filter.t0 - place).abs() < 1e-9, "{n}: {}", filter.t0);
        assert!((filter.period().get() - slope).abs() < 1e-9, "{n}");
    }
}

/// With a period known from before, the first ticks find the place alone: the mean of what
/// each says of it. So does a loop resumed and one anchored.
#[test]
fn a_known_period_leaves_the_place_to_be_found() {
    // Clocks a whole number of microseconds apart, so that the stamps give it exactly.
    let period = 0.02;
    // So narrow that its own gains are next to nothing.
    let narrow = hz(1e-9);
    let late = [3e-3, -1e-3, 2e-3, 0.0, -2e-3, 1e-3, 4e-3, -3e-3];
    let stamp = |n: usize| at(START + n as f64 * period + late[n]);
    let resumed = DelayLockedLoop::resume(narrow, stamp(0), seconds(period)).unwrap();
    let mut anchored = DelayLockedLoop::new(narrow, at(0.0), seconds(period)).unwrap();
    anchored.tick(at(period));
    anchored.anchor(stamp(0));
    for mut filter in [resumed, anchored] {
        let mut sum = 0.0;
        for n in 0..late.len() {
            if n > 0 {
                filter.tick(stamp(n));
            }
            sum += stamp(n).duration_since(stamp(0)).as_secs_f64() - n as f64 * period;
            let place = sum / (n + 1) as f64 + n as f64 * period;
            // The first tick's filtered time is read once there is a second.
            if n > 0 {
                assert!((filter.t0 - place).abs() < 1e-6, "{n}: {}", filter.t0);
            }
        }
    }
}
