//! The correction's figures, from its own loop worked out.
//!
//! A correction every `P = 0.25` s reads the error `e_k` and raises the tempo by
//! `r_k = e_k + I_k`, `I_k = I_{k-1} + 0.5 e_k P`, so `e_{k+1} = e_k - P r_k + P d`, where `d`
//! is the part by which the stated tempo is too slow. Taking differences,
//! `e_{k+2} = (2 - P - 0.5 P^2) e_{k+1} - (1 - P) e_k`: the poles are `r e^(±iθ)` with
//! `r^2 = 1 - P` and `cos θ = (2 - P - 0.5 P^2) / 2r`.

use crate::rig::{AHEAD, CORRECTION, Rig, Source};
use tutti_sync::FollowSettings;

const P: f64 = 0.25;

fn radius() -> f64 {
    (1.0 - P).sqrt()
}

fn angle() -> f64 {
    ((2.0 - P - 0.5 * P * P) / (2.0 * radius())).acos()
}

/// The error `k` corrections after one read `error` with no integral yet and a tempo stated
/// right.
fn from_error(error: f64, k: usize) -> f64 {
    let (r, a) = (radius(), angle());
    let next = error * (1.0 - P - 0.5 * P * P);
    let sine = (next / r - error * a.cos()) / a.sin();
    let k = k as f64;
    r.powf(k) * (error * (k * a).cos() + sine * (k * a).sin())
}

/// The error `k` corrections after the tempo stated became too slow by the part `d`, from no
/// error: `P d r^(k-1) sin kθ / sin θ`.
fn from_deficit(d: f64, k: usize) -> f64 {
    if k == 0 {
        return 0.0;
    }
    P * d * radius().powf(k as f64 - 1.0) * (k as f64 * angle()).sin() / angle().sin()
}

/// The tempo commands are left out under 0.01 bpm, which moves the error by some 0.02 ms.
fn assert_errors(errors: &[f64], expected: impl Fn(usize) -> f64) {
    for (k, error) in errors.iter().enumerate() {
        assert!(
            (error - expected(k)).abs() < 1.5e-4,
            "correction {k}: {error}, expected {}",
            expected(k)
        );
    }
}

/// A follower rolling with a 120 bpm source, its start's lateness long gone, about to correct.
fn rolling() -> (Rig, Source, u64) {
    let mut rig = Rig::new(FollowSettings::MIDI_CLOCK);
    let mut source = Source::new(0.0, 120.0);
    let start = rig.now;
    rig.start(&mut source);
    rig.roll(&source, 2_000);
    rig.advance_to_correction(&source, start);
    assert!(rig.error().abs() < 1e-4, "{}", rig.error());
    (rig, source, start)
}

/// The error a start leaves, 40 ms (the time from the reading to when the frame of the Play is
/// heard), is closed by the proportional part alone while it is over 10 ms: 2 % while it is
/// over 20 ms, 5 ms a correction, then a quarter of it each time. From the first error under
/// 10 ms the integral takes part. An integral that had gathered before would carry the
/// transport well past the source.
#[test]
fn a_starts_lateness_is_closed_without_winding_the_integral_up() {
    let mut rig = Rig::new(FollowSettings::MIDI_CLOCK);
    let mut source = Source::new(0.0, 120.0);
    rig.start(&mut source);
    rig.roll(&source, CORRECTION - 1);
    let errors = rig.corrections(&source, 20);
    let fine = 0.020 * (1.0 - P).powi(3);
    assert_errors(&errors, |k| match k {
        0..=4 => 0.040 - 0.005 * k as f64,
        5..=7 => 0.020 * (1.0 - P).powi(k as i32 - 4),
        _ => from_error(fine, k - 7),
    });
}

#[test]
fn an_error_of_8_ms_follows_the_loop_of_the_two_gains() {
    let (mut rig, mut source, _) = rolling();
    source.shift += 0.008 * 2.0;
    let errors = rig.corrections(&source, 16);
    assert_errors(&errors, |k| from_error(0.008, k));
}

/// A stated tempo 0.5 % slow, as a lagging estimate under a ramp is. The source's position
/// when the frame is heard is found with that tempo too, over the 40 ms to it, so the error
/// read begins `d * 40 ms` short, and the two responses add. The transport's own error peaks
/// at 3.5 ms (3.35 ms of the deficit and the 0.2 ms) and returns to nothing but the latter, where the proportional part alone would
/// keep 5 ms.
#[test]
fn a_tempo_stated_slow_is_taken_in_by_the_integral() {
    const D: f64 = 0.005;
    let (mut rig, mut source, _) = rolling();
    source.stated = 1.0 - D;
    let errors = rig.corrections(&source, 40);
    assert_errors(&errors, |k| from_deficit(D, k) + from_error(-D * AHEAD, k));
    let true_errors = errors.iter().map(|read| read + D * AHEAD);
    let peak = true_errors.fold(0.0, f64::max);
    assert!((peak - 0.0035).abs() < 2e-4, "{peak}");
    assert!(errors[39].abs() < 2e-4, "{}", errors[39]);
}

/// 1.5 % slow: the proportional part alone would stay 15 ms out, past the 10 ms under which
/// the integral always gathers. It gathers because the error does not shrink.
#[test]
fn a_deficit_the_proportional_part_cannot_close_is_still_taken_in() {
    let (mut rig, mut source, _) = rolling();
    source.stated = 0.985;
    let errors = rig.corrections(&source, 80);
    assert!(errors[79].abs() < 5e-4, "{}", errors[79]);
}

/// A tempo that rises 1 bpm a second, stated 0.45 s late, the lag of a 0.5 Hz loop. What is
/// sent holds for `P` from the frame heard 40 ms after the reading, so the transport would be
/// slow by `a (0.45 + 0.04 + P/2)` bpm: the correction adds just that, and the error at each
/// correction returns to none.
#[test]
fn a_ramp_is_followed_without_a_standing_error() {
    const LAG: f64 = 0.45;
    let (mut rig, mut source, _) = rolling();
    let from = rig.time();
    let tempo = |time: f64| 120.0 + (time - from).max(0.0);
    let base = source.beat(from);
    let mut command = None;
    for block in 0..1_500 {
        let time = rig.time();
        // The source's position is the integral of its tempo.
        let since = time - from;
        source.tempo = tempo(time);
        source.stated = tempo(time - LAG) / source.tempo;
        source.shift = 0.0;
        source.started = time - (base + 2.0 * since + since * since / 120.0) * 60.0 / source.tempo;
        let commands = rig.follow(&source);
        if block > 1_000 {
            for sent in commands {
                if let tutti_sync::tutti_timeline::Command::Tempo { map, .. } = sent {
                    let sent = map.constant_tempo().unwrap().get();
                    command = Some(sent - tempo(time - LAG));
                    assert!(rig.error().abs() < 5e-4, "{}", rig.error());
                }
            }
        }
    }
    // bpm, not a part: `a (lag + ahead + P/2)`.
    let expected = LAG + AHEAD + P / 2.0;
    let raised = command.unwrap();
    assert!(
        (raised - expected).abs() < 0.05,
        "{raised}, expected {expected}"
    );
}
