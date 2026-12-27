use crate::dll::DelayLockedLoop;
use core::num::NonZeroU32;
use core::time::Duration;
use tutti_midi1::Instant;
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

/// What [`Ticks`] follows: which spacings of ticks to accept, when to lock and when to give up.
///
/// Make them with [`new`](Self::new). `tutti-sync-midi` has those of MIDI Clock.
///
/// See [`Ticks`] for an example.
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
    /// Returns settings that lock after `lock_after` ticks in a row, each within a quarter period
    /// of its prediction, take a period from `min_period` to `max_period`, and lose the source
    /// after four periods of silence, or `min_silence` if that is longer.
    ///
    /// Returns `None` unless the periods are longer than zero, in order and finite, and
    /// `min_silence` is finite and not below zero.
    ///
    /// ```
    /// use core::num::NonZeroU32;
    /// use tutti_sync::TickSettings;
    /// use tutti_sync::tutti_units::Seconds;
    ///
    /// let quarter = NonZeroU32::new(24).unwrap();
    /// let (short, long, silence) = (Seconds::new(0.002), Seconds::new(0.2), Seconds::new(0.1));
    /// assert!(TickSettings::new(quarter, short, long, silence).is_some());
    /// // The longest period is shorter than the shortest.
    /// assert!(TickSettings::new(quarter, long, short, silence).is_none());
    /// ```
    #[must_use]
    pub const fn new(
        lock_after: NonZeroU32,
        min_period: Seconds,
        max_period: Seconds,
        min_silence: Seconds,
    ) -> Option<Self> {
        let (min_period, max_period) = (min_period.get(), max_period.get());
        let min_silence = min_silence.get();
        // A NaN fails every comparison.
        let periods = min_period > 0.0 && min_period <= max_period && max_period < f64::INFINITY;
        if !(periods && min_silence >= 0.0 && min_silence < f64::INFINITY) {
            return None;
        }
        Some(Self {
            lock_after: lock_after.get(),
            min_period,
            max_period,
            min_silence,
        })
    }

    fn is_period(&self, seconds: f64) -> bool {
        (self.min_period..=self.max_period).contains(&seconds)
    }
}

/// How far [`Ticks`] has come with its source.
///
/// See [`Ticks::tick`] for an example.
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

/// What [`Ticks`] has counted since it was made: ticks that were lost or came at the wrong time.
///
/// See [`Ticks::skip`] for an example.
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

/// Follows a tick from the times it arrives: how fast it goes, and where it is.
///
/// A *tick* is a message sent again and again at an even pace, such as the MIDI Timing Clock. The
/// times at which the ticks arrive are uneven. This type smooths them, counts the ticks, says when
/// it is *locked* (steady enough to trust) and notices when the ticks stop.
///
/// To move a transport along with a source, use a [`Follower`](crate::Follower) instead.
///
/// # Examples
///
/// A MIDI Clock at 125 bpm, a tick every 20 ms, which then stops:
///
/// ```
/// # use core::num::NonZeroU32;
/// # use tutti_sync::tutti_units::Seconds;
/// use tutti_sync::{TickSettings, TickState, Ticks};
/// use tutti_sync::tutti_midi1::Instant;
///
/// # let settings = TickSettings::new(
/// #     NonZeroU32::new(24).unwrap(),
/// #     Seconds::new(0.002),
/// #     Seconds::new(0.2),
/// #     Seconds::new(0.1),
/// # )
/// # .unwrap();
/// let mut clock = Ticks::new(settings);
/// for n in 0..48 {
///     clock.tick(Instant::from_micros(n * 20_000));
/// }
/// assert_eq!(clock.state(), TickState::Locked);
/// assert_eq!(clock.index(), Some(47)); // the first tick is 0
/// assert!((clock.position(Instant::from_micros(950_000)).unwrap() - 47.5).abs() < 1e-6);
///
/// let lost_at = clock.deadline().unwrap();
/// assert_eq!(lost_at, Instant::from_micros(47 * 20_000 + 100_000));
/// assert!(clock.on_timeout(lost_at));
/// assert_eq!(clock.state(), TickState::Seeding);
/// ```
///
/// # Lock, missed ticks and silence
///
/// - The first two ticks that are a period apart give the first period.
/// - It locks ([`TickState::Locked`]) after [`TickSettings`]' count of ticks in a row, each within
///   a quarter period of when it was expected.
/// - When four ticks in a row are early, or four late, by more than twice the usual jitter, the
///   tempo has changed. The smoothing widens to 2 Hz, to follow more quickly, until it locks
///   again.
/// - A tick half a period or more from when it was expected is not used. If the next one is off
///   by the same, and that is a whole number of periods (each to a quarter of one), those ticks
///   were missed, and are counted. If the next is on time, the odd one was late.
/// - Three such ticks in a row that fit neither start it again from the last two.
/// - A silence of four periods, or the settings' least, whichever is longer, loses the source.
///   [`on_timeout`](Self::on_timeout) at [`deadline`](Self::deadline) says so.
/// - A source that returns is taken up with the period it had, from the first tick spaced from the
///   one before, and followed quickly until it locks. The silence is counted as ticks of that
///   period, which is right if the source went on at its tempo, and an estimate otherwise.
///
/// Every call takes constant time and none allocates. The arrival times are those of one input, so
/// they do not go back.
///
/// # Algorithm
///
/// The smoothing is the second-order delay-locked loop of F. Adriaensen, "Using a DLL to filter
/// time", sections 3 and 4. It starts 2 Hz wide and narrows to 0.5 Hz on lock. Over its first ticks
/// it is a least-squares line through all of them, so no single interval is left in the period.
/// When it is started again, it begins in the same way.
///
/// Its angular step `2πBT`, `B` the bandwidth and `T` the period, is limited to 0.5: past `√2` the
/// loop is unstable, and its damping falls away from the designed one well before.
///
/// The usual jitter is at least 0.5 ms. It is measured from the difference of each tick's lateness
/// and the one before, so a steady lag does not raise it. Jitter alone widens the loop about once
/// in a million ticks.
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
    ///
    /// See [`Ticks`] for an example.
    #[must_use]
    pub fn new(settings: TickSettings) -> Self {
        Self {
            settings,
            seen: Seen::Nothing,
            count: 0,
            counts: TickCounts::default(),
        }
    }

    /// Takes a tick that arrived at `at`, and returns the state after it.
    ///
    /// A tick that arrives at or after the [`deadline`](Self::deadline) is the first after a loss,
    /// as if [`on_timeout`](Self::on_timeout) had been called. Call that first to learn of it.
    ///
    /// # Examples
    ///
    /// ```
    /// # use core::num::NonZeroU32;
    /// # use tutti_sync::tutti_units::Seconds;
    /// use tutti_sync::{TickSettings, TickState, Ticks};
    /// use tutti_sync::tutti_midi1::Instant;
    ///
    /// let tick = |n: u64| Instant::from_micros(n * 20_000);
    /// # let settings = TickSettings::new(
    /// #     NonZeroU32::new(24).unwrap(),
    /// #     Seconds::new(0.002),
    /// #     Seconds::new(0.2),
    /// #     Seconds::new(0.1),
    /// # )
    /// # .unwrap();
    /// let mut clock = Ticks::new(settings);
    /// // One tick says nothing about the pace.
    /// assert_eq!(clock.tick(tick(0)), TickState::Seeding);
    /// assert_eq!(clock.tick(tick(1)), TickState::Acquiring);
    /// // MIDI Clock locks after a quarter note.
    /// for n in 2..48 {
    ///     clock.tick(tick(n));
    /// }
    /// assert_eq!(clock.state(), TickState::Locked);
    /// ```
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

    /// Counts `periods` ticks that are known not to have arrived.
    ///
    /// Call it before the [`tick`](Self::tick) that follows them, when each tick carries its
    /// number. Without a period this does nothing.
    ///
    /// # Examples
    ///
    /// Two ticks are lost on the way:
    ///
    /// ```
    /// # use core::num::NonZeroU32;
    /// # use tutti_sync::tutti_units::Seconds;
    /// use tutti_sync::{TickSettings, Ticks};
    /// use tutti_sync::tutti_midi1::Instant;
    ///
    /// let tick = |n: u64| Instant::from_micros(n * 20_000);
    /// # let settings = TickSettings::new(
    /// #     NonZeroU32::new(24).unwrap(),
    /// #     Seconds::new(0.002),
    /// #     Seconds::new(0.2),
    /// #     Seconds::new(0.1),
    /// # )
    /// # .unwrap();
    /// let mut clock = Ticks::new(settings);
    /// for n in 0..48 {
    ///     clock.tick(tick(n));
    /// }
    /// clock.skip(2); // ticks 48 and 49
    /// clock.tick(tick(50));
    /// assert_eq!(clock.index(), Some(50));
    /// assert_eq!(clock.counts().missed, 2);
    /// ```
    pub fn skip(&mut self, periods: u32) {
        if let Seen::Tracking(tracking) = &mut self.seen {
            tracking.filter.skip(periods);
            self.count = self.count.saturating_add(u64::from(periods));
            self.counts.missed = self.counts.missed.saturating_add(u64::from(periods));
        }
    }

    /// Takes a tick from a source that may have moved its ticks: the period stays, and the timing
    /// starts from this arrival.
    ///
    /// The first Timing Clock after a MIDI Start is one, since a source may set its timing anew
    /// there. It follows quickly until it locks again.
    ///
    /// The period is the one from before, even after a silence. Without one this is a
    /// [`tick`](Self::tick).
    ///
    /// # Examples
    ///
    /// The source restarts 7 ms off its old pace:
    ///
    /// ```
    /// # use core::num::NonZeroU32;
    /// # use tutti_sync::tutti_units::Seconds;
    /// use tutti_sync::{TickSettings, TickState, Ticks};
    /// use tutti_sync::tutti_midi1::Instant;
    ///
    /// # let settings = TickSettings::new(
    /// #     NonZeroU32::new(24).unwrap(),
    /// #     Seconds::new(0.002),
    /// #     Seconds::new(0.2),
    /// #     Seconds::new(0.1),
    /// # )
    /// # .unwrap();
    /// let mut clock = Ticks::new(settings);
    /// for n in 0..48 {
    ///     clock.tick(Instant::from_micros(n * 20_000));
    /// }
    /// let restart = Instant::from_micros(48 * 20_000 + 7_000);
    /// assert_eq!(clock.anchor(restart), TickState::Acquiring);
    /// assert!((clock.position(restart).unwrap() - 48.0).abs() < 1e-6);
    /// assert!((clock.period().unwrap().get() - 0.02).abs() < 1e-9);
    /// ```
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

    /// Loses the source if `now` has reached the [`deadline`](Self::deadline), and returns whether
    /// it did.
    ///
    /// The period and the count are kept for its return.
    ///
    /// See [`Ticks`] for an example.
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

    /// Returns where the source is at `at`, in ticks, or `None` while there is no period.
    ///
    /// It is [`index`](Self::index) on the latest tick's smoothed time and one more on the next
    /// one's expected time, linear in between and past it.
    ///
    /// See [`Ticks`] for an example.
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
