use core::f64::consts::{PI, SQRT_2};
use tutti_ump::Instant;
use tutti_units::{PositiveHz, Seconds};

/// The largest angular step per tick, `2πBT`, the coefficients are made from.
///
/// The second-order loop is stable only below `√2`, and its damping falls away from the
/// designed one well before that, so a bandwidth that is wide for the period (2 Hz for ticks
/// under 25 a second) is narrowed to this.
const MAX_OMEGA: f64 = 0.5;

/// A second-order delay-locked loop over the arrival times of a periodic tick: it gives each
/// tick a filtered time and the period a filtered length, in constant memory.
///
/// It is the loop of F. Adriaensen, "Using a DLL to filter time", sections 3 and 4. With `t1`
/// the predicted arrival of the next tick and `e2` the period estimate, a tick arriving at `t`
/// does:
///
/// ```text
/// e   = t - t1
/// t0  = t1
/// t1 += b*e + e2
/// e2 += c*e          w = 2*pi*B*T,  b = sqrt(2)*w,  c = w*w
/// ```
///
/// `B` is the bandwidth and `T` the period at the time the bandwidth is set. `w` is limited to
/// 0.5, which narrows a bandwidth above `1 / (4πT)`.
///
/// The loop takes every tick it is given. A tick far from its prediction (about half a period
/// or more) is not jitter, and the caller keeps it out, as [`Ticks`](crate::Ticks) does.
///
/// # Examples
///
/// ```
/// use tutti_sync::DelayLockedLoop;
/// use tutti_sync::tutti_ump::Instant;
/// use tutti_sync::tutti_units::{PositiveHz, Seconds};
///
/// let half_hertz = PositiveHz::new(0.5).unwrap();
/// let first = Instant::from_micros(0);
/// let mut filter = DelayLockedLoop::new(half_hertz, first, Seconds::new(0.02)).unwrap();
///
/// // A tick on time leaves no residual.
/// assert_eq!(filter.tick(Instant::from_micros(20_000)), Seconds::new(0.0));
/// // Half way to the next one.
/// assert!((filter.phase(Instant::from_micros(30_000)) - 0.5).abs() < 1e-9);
/// ```
#[derive(Clone, Debug)]
pub struct DelayLockedLoop {
    /// The first tick: `t0` and `t1` are seconds after it.
    epoch: Instant,
    t0: f64,
    t1: f64,
    e2: f64,
    b: f64,
    c: f64,
}

impl DelayLockedLoop {
    /// Creates a loop of `bandwidth` from a tick at `first` and the nominal `period`, which
    /// predicts the next tick one period later.
    ///
    /// `None` if `period` is not finite and longer than zero.
    #[must_use]
    pub fn new(bandwidth: PositiveHz, first: Instant, period: Seconds) -> Option<Self> {
        let period = period.get();
        if !(period.is_finite() && period > 0.0) {
            return None;
        }
        let mut new = Self {
            epoch: first,
            t0: 0.0,
            t1: period,
            e2: period,
            b: 0.0,
            c: 0.0,
        };
        new.set_bandwidth(bandwidth);
        Some(new)
    }

    /// Changes the bandwidth, with coefficients for the present period estimate. The
    /// prediction and the estimate stay.
    pub fn set_bandwidth(&mut self, bandwidth: PositiveHz) {
        let omega = (2.0 * PI * bandwidth.get() * self.e2).min(MAX_OMEGA);
        self.b = SQRT_2 * omega;
        self.c = omega * omega;
    }

    /// Takes a tick that arrived at `at` and returns its residual `e`: how long after its
    /// predicted time it came, negative if before.
    ///
    /// The filtered time of this tick is `at` less the residual.
    pub fn tick(&mut self, at: Instant) -> Seconds {
        let e = self.residual(at).get();
        self.t0 = self.t1;
        self.t1 += self.b * e + self.e2;
        self.e2 += self.c * e;
        Seconds::new(e)
    }

    /// Returns the period estimate, `e2`.
    #[must_use]
    pub fn period(&self) -> Seconds {
        Seconds::new(self.e2)
    }

    /// Returns where `at` is between the latest tick and the next, in periods after the
    /// latest one's filtered time `t0`: `(at - t0) / (t1 - t0)`.
    ///
    /// It is past 1 once the next tick is overdue and negative before `t0`.
    #[must_use]
    pub fn phase(&self, at: Instant) -> f64 {
        let span = self.t1 - self.t0;
        let span = if span > 0.0 { span } else { self.e2 };
        (self.since_epoch(at) - self.t0) / span
    }

    /// The residual a tick at `at` would have.
    pub(crate) fn residual(&self, at: Instant) -> Seconds {
        Seconds::new(self.since_epoch(at) - self.t1)
    }

    /// Passes over one tick's place without an update: the prediction moves one period on.
    pub(crate) fn coast(&mut self) {
        self.t0 = self.t1;
        self.t1 += self.e2;
    }

    /// Moves the prediction `periods` periods later: ticks that never arrived.
    pub(crate) fn skip(&mut self, periods: u32) {
        let span = f64::from(periods) * self.e2;
        self.t0 += span;
        self.t1 += span;
    }

    fn since_epoch(&self, at: Instant) -> f64 {
        let (at, epoch) = (at.as_micros(), self.epoch.as_micros());
        let micros = if at >= epoch {
            (at - epoch) as f64
        } else {
            -((epoch - at) as f64)
        };
        micros * 1e-6
    }
}
