use tutti_sync::tutti_ump::Instant;
use tutti_sync::tutti_units::{PositiveHz, Seconds};
use tutti_sync::{TickSettings, TickState, Ticks};

pub(crate) fn hz(hz: f64) -> PositiveHz {
    PositiveHz::new(hz).unwrap()
}

/// The instant `seconds` after the origin, to the microsecond.
pub(crate) fn at(seconds: f64) -> Instant {
    Instant::from_micros((seconds * 1e6).round() as u64)
}

pub(crate) fn seconds(seconds: f64) -> Seconds {
    Seconds::new(seconds)
}

/// The spacing of MIDI Timing Clocks at `bpm`: 24 to a quarter note.
pub(crate) fn clock_period(bpm: f64) -> f64 {
    60.0 / bpm / 24.0
}

/// xorshift64 with a fixed seed.
pub(crate) struct Random(u64);

impl Random {
    pub(crate) fn new() -> Self {
        Self(0x9e37_79b9_7f4a_7c15)
    }

    /// Uniform, of mean zero and the given standard deviation.
    pub(crate) fn jitter(&mut self, deviation: f64) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        let unit = (self.0 >> 11) as f64 / (1u64 << 53) as f64;
        (unit - 0.5) * 12.0_f64.sqrt() * deviation
    }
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
