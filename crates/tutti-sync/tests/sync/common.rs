use tutti_sync::tutti_ump::Instant;
use tutti_sync::{TickSettings, TickState, Ticks};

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
    let mut clock = Ticks::new(TickSettings::MIDI_CLOCK);
    feed(&mut clock, 0..ticks);
    assert_eq!(clock.state(), TickState::Locked);
    clock
}
