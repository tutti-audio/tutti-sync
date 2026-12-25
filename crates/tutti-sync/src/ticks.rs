use crate::dll::DelayLockedLoop;
use core::time::Duration;
use tutti_ump::Instant;
use tutti_units::{PositiveHz, Seconds};

/// The bandwidth while finding the period and the phase.
const WIDE: PositiveHz = bandwidth(2.0);
/// The bandwidth once locked.
const NARROW: PositiveHz = bandwidth(0.5);
/// How many residuals in a row, of one sign and each past twice the deviation, widen the loop.
const DRIFTING: u32 = 4;
/// How many ticks in a row past half a period, none explained by missed ticks, start the loop
/// again.
const LOST_PLACE: u32 = 3;
/// The least deviation the loop widens against, in seconds: under it, the arrivals of a clean
/// source would make any small change of tempo widen the loop.
const DEVIATION_FLOOR: f64 = 0.5e-3;
/// How many ticks the running deviation averages over.
const DEVIATION_TICKS: f64 = 48.0;
/// The silence, in periods, after which the source is lost.
const SILENT_PERIODS: f64 = 4.0;

const fn bandwidth(hz: f64) -> PositiveHz {
    match PositiveHz::new(hz) {
        Some(hz) => hz,
        None => panic!("a bandwidth is longer than zero"),
    }
}

/// What [`Ticks`] follows: the periods a source can have, how long it takes to lock and how
/// long a silence it may keep.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TickSettings {
    /// The ticks in a row, each within a quarter period of its prediction, that lock.
    lock_after: u32,
    /// The shortest and longest spacing of two ticks that can be a period, in seconds.
    min_period: f64,
    max_period: f64,
    /// The least silence that loses the source, in seconds.
    min_silence: f64,
}

impl TickSettings {
    /// MIDI Timing Clock, 24 to a quarter note: it locks after a quarter note and is lost after
    /// four periods of silence, or 100 ms if that is longer. A period is from 2 ms to 200 ms,
    /// 12.5 to 1250 bpm.
    pub const MIDI_CLOCK: Self = Self {
        lock_after: 24,
        min_period: 0.002,
        max_period: 0.2,
        min_silence: 0.1,
    };

    /// MIDI Time Code Quarter Frames, four to a frame: it locks after sixteen, two groups of
    /// eight, and is lost after four periods of silence, or 50 ms if that is longer. A period
    /// is from 4 ms to 20 ms, a speed from about half to twice.
    pub const MTC: Self = Self {
        lock_after: 16,
        min_period: 0.004,
        max_period: 0.02,
        min_silence: 0.05,
    };

    fn is_period(&self, seconds: f64) -> bool {
        (self.min_period..=self.max_period).contains(&seconds)
    }
}

/// How far [`Ticks`] has come with its source.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TickState {
    /// No period yet: there is no position.
    #[default]
    Seeding,
    /// A period from the first ticks, under the wide loop: the figures move.
    Acquiring,
    /// The narrow loop follows the source.
    Locked,
    /// It was locked and the residuals drifted one way: the wide loop follows a change of tempo
    /// until it locks again.
    Relocking,
}

/// What [`Ticks`] has counted since it was made.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct TickCounts {
    /// Ticks that never arrived and were counted into the position.
    pub missed: u64,
    /// Ticks past half a period from their prediction, which the loop was not updated with.
    pub outliers: u64,
    /// Times the loop was started again because ticks stayed away from its predictions.
    pub reseeds: u64,
}

/// The loop and what it has seen, once there is a period.
#[derive(Clone, Debug)]
struct Tracking {
    filter: DelayLockedLoop,
    latest: Instant,
    state: TickState,
    /// The residual of the latest tick given to the loop.
    residual: f64,
    /// Ticks in a row within a quarter period, and the sum of their half squared differences.
    on_time: u32,
    squares: f64,
    /// The variance of the residuals while locked, from the half squared difference of each and
    /// the one before: a lag that stays or grows slowly, as under a change of tempo, adds
    /// almost nothing to it.
    variance: f64,
    /// Residuals in a row past twice the deviation, negative for early ones.
    drifting: i32,
    /// The residual of the tick before, if it was past half a period, and how many such ticks
    /// are in a row.
    outlier: f64,
    outliers: u32,
}

impl Tracking {
    /// The loop for two ticks `first` and `second`, `period` seconds apart.
    fn new(first: Instant, second: Instant, period: f64) -> Option<Self> {
        let mut filter = DelayLockedLoop::new(WIDE, first, Seconds::new(period))?;
        filter.tick(second);
        Some(Self {
            filter,
            latest: second,
            state: TickState::Acquiring,
            residual: 0.0,
            on_time: 0,
            squares: 0.0,
            variance: 0.0,
            drifting: 0,
            outlier: 0.0,
            outliers: 0,
        })
    }

    /// The wide loop from a tick at `at` and a period known from before.
    fn resume(at: Instant, period: f64) -> Option<Self> {
        let filter = DelayLockedLoop::resume(WIDE, at, Seconds::new(period))?;
        Some(Self {
            filter,
            latest: at,
            state: TickState::Acquiring,
            residual: 0.0,
            on_time: 0,
            squares: 0.0,
            variance: 0.0,
            drifting: 0,
            outlier: 0.0,
            outliers: 0,
        })
    }

    /// Takes the phase from a tick at `at` and finds the source again with the wide loop.
    fn anchor(&mut self, at: Instant) {
        self.filter.anchor(at);
        self.filter.set_bandwidth(WIDE);
        self.latest = at;
        self.state = TickState::Acquiring;
        self.residual = 0.0;
        self.on_time = 0;
        self.squares = 0.0;
        self.drifting = 0;
        self.outlier = 0.0;
        self.outliers = 0;
    }

    /// Updates the loop with a tick within half a period of its prediction.
    fn follow(&mut self, at: Instant, settings: &TickSettings) {
        self.outlier = 0.0;
        self.outliers = 0;
        let period = self.filter.period().get();
        let e = self.filter.tick(at).get();
        let change = e - self.residual;
        self.residual = e;
        let spread = change * change / 2.0;
        if e.abs() < period / 4.0 {
            self.on_time = self.on_time.saturating_add(1);
            self.squares += spread;
        } else {
            self.on_time = 0;
            self.squares = 0.0;
        }
        match self.state {
            TickState::Locked => {
                let floor = DEVIATION_FLOOR * DEVIATION_FLOOR;
                let variance = self.variance.max(floor);
                // One stray tick counts as three deviations at most.
                self.variance += (spread.min(9.0 * variance) - self.variance) / DEVIATION_TICKS;
                if e * e > 4.0 * variance {
                    self.drifting = if e > 0.0 {
                        self.drifting.max(0) + 1
                    } else {
                        self.drifting.min(0) - 1
                    };
                    if self.drifting.unsigned_abs() >= DRIFTING {
                        self.filter.set_bandwidth(WIDE);
                        self.state = TickState::Relocking;
                        self.on_time = 0;
                        self.squares = 0.0;
                    }
                } else {
                    self.drifting = 0;
                }
            }
            _ => {
                if self.on_time >= settings.lock_after {
                    self.filter.set_bandwidth(NARROW);
                    self.state = TickState::Locked;
                    self.variance = self.squares / f64::from(self.on_time);
                    self.drifting = 0;
                }
            }
        }
    }
}

#[derive(Clone, Debug, Default)]
enum Seen {
    #[default]
    Nothing,
    One(Instant),
    Tracking(Tracking),
    /// Silent since the tick at `latest`, with the period it had.
    Lost {
        latest: Instant,
        period: f64,
    },
    /// Ticks again after a silence, not yet a spacing apart: `lost` is the last tick before the
    /// silence and `count` the ticks up to it.
    Returning {
        lost: Instant,
        count: u64,
        period: f64,
        latest: Instant,
    },
}

/// A periodic tick followed from its arrival times: a delay-locked loop, a count of ticks and
/// the rules for lock, a change of tempo, a missed or stray tick and silence.
///
/// The loop is the second-order one of F. Adriaensen, "Using a DLL to filter time", sections 3
/// and 4. Its angular step `2πBT`, `B` the bandwidth and `T` the period, is limited to 0.5:
/// past `√2` the loop is unstable, and its damping falls away from the designed one well
/// before.
///
/// - The first two ticks a period apart seed a 2 Hz loop, which predicts from then on. Over
///   its first ticks it is a least-squares line through all of them, so no single interval is
///   left in the period; a loop started again begins so anew.
/// - [`TickState::Locked`] after [`TickSettings`]' count of ticks in a row within a quarter
///   period of their predictions; the loop narrows to 0.5 Hz.
/// - Four residuals in a row of one sign, each past twice the running deviation (taken as at
///   least 0.5 ms), widen it to 2 Hz until it locks again. The deviation is that of the
///   jitter, measured from the difference of each residual and the one before, so a lag does
///   not raise it. Jitter alone widens the loop about once in a million ticks.
/// - A tick half a period or more from its prediction is not given to the loop. If the next one
///   is off by the same, and that is a whole number of periods (each to a quarter of one),
///   those periods were missed ticks and are counted; if it is on the old prediction, the odd one was late. Three
///   in a row that fit neither start the loop again from the last two.
/// - A silence of four periods or the settings' least, whichever is longer, loses the source:
///   [`on_timeout`](Self::on_timeout) at [`deadline`](Self::deadline).
/// - The source that returns is taken up with the period it had, under the wide loop, from the
///   first tick spaced from the one before; the silence is counted as ticks of that period.
///   That count is right if the source went on at its tempo, and an estimate otherwise.
///
/// Every call takes constant time and none allocates. The arrivals are those of one input, so
/// they do not go back.
///
/// # Examples
///
/// ```
/// use tutti_sync::{TickSettings, TickState, Ticks};
/// use tutti_sync::tutti_ump::Instant;
///
/// // MIDI clock at 125 bpm: a clock every 20 ms.
/// let mut clock = Ticks::new(TickSettings::MIDI_CLOCK);
/// for n in 0..48 {
///     clock.tick(Instant::from_micros(n * 20_000));
/// }
/// assert_eq!(clock.state(), TickState::Locked);
/// assert_eq!(clock.index(), Some(47));
/// assert!((clock.position(Instant::from_micros(950_000)).unwrap() - 47.5).abs() < 1e-6);
///
/// let lost_at = clock.deadline().unwrap();
/// assert_eq!(lost_at, Instant::from_micros(47 * 20_000 + 100_000));
/// assert!(clock.on_timeout(lost_at));
/// assert_eq!(clock.state(), TickState::Seeding);
/// ```
#[derive(Clone, Debug)]
pub struct Ticks {
    settings: TickSettings,
    seen: Seen,
    /// The ticks of the source so far, missed ones included.
    count: u64,
    counts: TickCounts,
}

impl Ticks {
    /// Creates a follower of ticks as `settings` describe them.
    #[must_use]
    pub fn new(settings: TickSettings) -> Self {
        Self {
            settings,
            seen: Seen::Nothing,
            count: 0,
            counts: TickCounts::default(),
        }
    }

    /// Takes a tick that arrived at `at`.
    ///
    /// One that arrives at or after the [`deadline`](Self::deadline) is the first after a loss,
    /// as if [`on_timeout`](Self::on_timeout) had been called: call that first to learn of it.
    pub fn tick(&mut self, at: Instant) -> TickState {
        self.on_timeout(at);
        let before = self.count;
        self.count = self.count.saturating_add(1);
        match &mut self.seen {
            Seen::Nothing => self.seen = Seen::One(at),
            &mut Seen::Lost { latest, period } => {
                self.seen = Seen::Returning {
                    lost: latest,
                    count: before,
                    period,
                    latest: at,
                };
            }
            &mut Seen::Returning {
                lost,
                count,
                period,
                latest,
            } => {
                // Ticks delivered together after a stall were each counted as they came: the
                // silence is measured once they are spaced again, and takes them in.
                if at.duration_since(latest).as_secs_f64() < self.settings.min_period {
                    self.seen = Seen::Returning {
                        lost,
                        count,
                        period,
                        latest: at,
                    };
                } else {
                    // A silence too long to count saturates.
                    let elapsed = at.duration_since(lost).as_secs_f64() / period;
                    let counted = count.saturating_add((elapsed + 0.5) as u64);
                    let missed = counted.saturating_sub(self.count);
                    self.counts.missed = self.counts.missed.saturating_add(missed);
                    self.count = self.count.max(counted);
                    self.seen = Tracking::resume(at, period).map_or(Seen::One(at), Seen::Tracking);
                }
            }
            Seen::One(first) => {
                let first = *first;
                let apart = at.duration_since(first).as_secs_f64();
                self.seen = match Tracking::new(first, at, apart) {
                    Some(tracking) if self.settings.is_period(apart) => Seen::Tracking(tracking),
                    _ => Seen::One(at),
                };
            }
            Seen::Tracking(tracking) => {
                let previous = tracking.latest;
                tracking.latest = at;
                let period = tracking.filter.period().get();
                let e = tracking.filter.residual(at).get();
                if e.abs() <= period / 2.0 {
                    tracking.follow(at, &self.settings);
                } else {
                    let before = tracking.outlier;
                    // The whole periods the tick before was late by, to the nearest.
                    let periods = (before / period + 0.5) as u32;
                    let shift = f64::from(periods) * period;
                    // Missed ticks leave a whole number of periods, twice over. A source that
                    // moved its phase leaves the same shift twice and no whole number.
                    if periods >= 1
                        && (e - shift).abs() < period / 4.0
                        && (e - before).abs() < period / 4.0
                    {
                        self.counts.missed = self.counts.missed.saturating_add(u64::from(periods));
                        self.count = self.count.saturating_add(u64::from(periods));
                        tracking.filter.skip(periods);
                        tracking.follow(at, &self.settings);
                    } else {
                        self.counts.outliers = self.counts.outliers.saturating_add(1);
                        tracking.on_time = 0;
                        tracking.squares = 0.0;
                        tracking.drifting = 0;
                        tracking.outlier = e;
                        tracking.outliers = tracking.outliers.saturating_add(1);
                        let apart = at.duration_since(previous).as_secs_f64();
                        // Ticks delivered together have no period between them: wait.
                        let again = (tracking.outliers >= LOST_PLACE
                            && self.settings.is_period(apart))
                        .then(|| Tracking::new(previous, at, apart))
                        .flatten();
                        match again {
                            Some(again) => {
                                *tracking = again;
                                self.counts.reseeds = self.counts.reseeds.saturating_add(1);
                            }
                            None => tracking.filter.coast(),
                        }
                    }
                }
            }
        }
        self.state()
    }

    /// Counts `periods` ticks that are known not to have arrived, before the
    /// [`tick`](Self::tick) that follows them, as when each tick carries its number. Without a
    /// period this does nothing.
    pub fn skip(&mut self, periods: u32) {
        if let Seen::Tracking(tracking) = &mut self.seen {
            tracking.filter.skip(periods);
            self.count = self.count.saturating_add(u64::from(periods));
            self.counts.missed = self.counts.missed.saturating_add(u64::from(periods));
        }
    }

    /// Takes a tick whose place on the source's grid is known: the period stays and the phase is
    /// this arrival's, under the wide loop until it locks again. The first Timing Clock after a
    /// MIDI Start is one, since a source may set its phase anew there.
    ///
    /// The period is the one from before even after a silence. Without one this is a
    /// [`tick`](Self::tick).
    pub fn anchor(&mut self, at: Instant) -> TickState {
        self.on_timeout(at);
        match &mut self.seen {
            Seen::Tracking(tracking) => tracking.anchor(at),
            &mut Seen::Lost { period, .. } | &mut Seen::Returning { period, .. } => {
                self.seen = Tracking::resume(at, period).map_or(Seen::One(at), Seen::Tracking);
            }
            Seen::Nothing | Seen::One(_) => return self.tick(at),
        }
        self.count = self.count.saturating_add(1);
        self.state()
    }

    /// Loses the source if `now` has reached the [`deadline`](Self::deadline), and says
    /// whether it did. The period and the count are kept for its return.
    pub fn on_timeout(&mut self, now: Instant) -> bool {
        let Seen::Tracking(tracking) = &self.seen else {
            return false;
        };
        let (latest, period) = (tracking.latest, tracking.filter.period().get());
        let lost = self.deadline().is_some_and(|deadline| now >= deadline);
        if lost {
            self.seen = Seen::Lost { latest, period };
        }
        lost
    }

    /// Returns when the source is lost if no tick arrives before, or `None` while there is no
    /// period.
    #[must_use]
    pub fn deadline(&self) -> Option<Instant> {
        let Seen::Tracking(tracking) = &self.seen else {
            return None;
        };
        let silence =
            (SILENT_PERIODS * tracking.filter.period().get()).max(self.settings.min_silence);
        let silence = Duration::try_from_secs_f64(silence).ok()?;
        tracking.latest.checked_add(silence)
    }

    /// Returns how far it has come with the source.
    #[must_use]
    pub fn state(&self) -> TickState {
        match &self.seen {
            Seen::Tracking(tracking) => tracking.state,
            _ => TickState::Seeding,
        }
    }

    /// Returns the filtered period, or `None` while there is none.
    #[must_use]
    pub fn period(&self) -> Option<Seconds> {
        match &self.seen {
            Seen::Tracking(tracking) => Some(tracking.filter.period()),
            _ => None,
        }
    }

    /// Returns the number of the latest tick, the first being 0 and missed ones counted, or
    /// `None` before any.
    #[must_use]
    pub fn index(&self) -> Option<u64> {
        self.count.checked_sub(1)
    }

    /// Returns where the source is at `at`, in ticks: [`index`](Self::index) on the latest
    /// tick's filtered time and one more on the next one's predicted time, linear in between
    /// and past it. `None` while there is no period.
    #[must_use]
    pub fn position(&self, at: Instant) -> Option<f64> {
        let Seen::Tracking(tracking) = &self.seen else {
            return None;
        };
        Some(self.index()? as f64 + tracking.filter.phase(at))
    }

    /// Returns what has been counted.
    #[must_use]
    pub fn counts(&self) -> TickCounts {
        self.counts
    }
}
