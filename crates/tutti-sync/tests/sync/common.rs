use core::num::NonZeroU32;

use tutti_sync::tutti_midi1::Instant;
use tutti_sync::tutti_units::Seconds;
use tutti_sync::{TickSettings, TickState, Ticks};

/// The settings for a train of 24 ticks to a quarter note: it locks after a quarter note, takes a
/// period from 2 ms to 200 ms, and is lost after four periods of silence or 100 ms.
pub(crate) const TICKS: TickSettings = TickSettings::new(
    NonZeroU32::new(24).unwrap(),
    Seconds::new(0.002),
    Seconds::new(0.2),
    Seconds::new(0.1),
)
.unwrap();

/// The instant `seconds` after the origin, to the microsecond.
pub(crate) fn at(seconds: f64) -> Instant {
    Instant::from_micros((seconds * 1e6).round() as u64)
}

/// The spacing of MIDI Timing Clocks at `bpm`: 24 to a quarter note.
pub(crate) fn clock_period(bpm: f64) -> f64 {
    60.0 / bpm / 24.0
}

/// The period of a Timing Clock at 120 bpm: 1/48 s.
pub(crate) const PERIOD: f64 = 1.0 / 48.0;

/// Gives `clock` the ticks `numbers` of a train of period `PERIOD` from the origin.
pub(crate) fn feed(clock: &mut Ticks, numbers: core::ops::Range<u32>) {
    for n in numbers {
        clock.tick(at(f64::from(n) * PERIOD));
    }
}

/// A MIDI clock follower locked on `ticks` clean ticks at 120 bpm.
pub(crate) fn locked(ticks: u32) -> Ticks {
    let mut clock = Ticks::new(TICKS);
    feed(&mut clock, 0..ticks);
    assert_eq!(clock.state(), TickState::Locked);
    clock
}
