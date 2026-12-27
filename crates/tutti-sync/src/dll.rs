use core::f64::consts::{PI, SQRT_2};
use tutti_midi1::Instant;
use tutti_units::{PositiveHz, Seconds};

/// The largest angular step per tick, `2πBT`, the coefficients are made from.
///
/// The second-order loop is stable only below `√2`, and its damping falls away from the
/// designed one well before that, so a bandwidth that is wide for the period (2 Hz for ticks
/// under 25 a second) is narrowed to this.
const MAX_OMEGA: f64 = 0.5;

/// A second-order delay-locked loop over the arrival times of a periodic tick: it gives each
/// tick a filtered time and the period a filtered length, in constant memory, and it starts
/// with a growing memory.
///
/// It is the loop of F. Adriaensen, "Using a DLL to filter time", sections 3 and 4. With `t1`
/// the predicted arrival of the next tick and `e2` the period estimate, a tick arriving at `t`
/// does:
///
/// ```text
/// e   = t - t1
/// t1 += b*e + e2
/// e2 += c*e          w = 2*pi*B*T,  b = sqrt(2)*w,  c = w*w
/// t0  = t1 - e2
/// ```
///
/// `B` is the bandwidth and `T` the period at the time the bandwidth is set. `w` is limited to
/// 0.5, which narrows a bandwidth above `1 / (4πT)`.
///
/// `t0` is the latest tick's filtered time, its arrival taken into account; section 4 of
/// Adriaensen reads the time predicted for it, which leaves its own arrival out.
///
/// # The first ticks
///
/// A period taken from two arrivals carries their whole error. So the gains are at first
/// those of a least-squares straight line through every tick seen, the first-degree expanding
/// memory polynomial filter (Reyneke, Morrison, Kourie and de Ridder, "Polynomial filtering:
/// to any degree on irregularly sampled data", Automatika 53(4), 2012, section 6.4, after
/// Morrison, 1969). For the `n`th tick, `n` from 1, it corrects the place by
/// `2(2n-1) / (n(n+1))` of the residual from the line and the period by `6 / (n(n+1))` of it,
/// which in the terms above, `t1` being predicted from both, is
///
/// ```text
/// b = 4/n,  c = 6 / (n(n+1))
/// ```
///
/// Each gain is that or the bandwidth's, whichever is larger, so the fit's memory grows until
/// the loop's takes over, without a step. A loop whose period is known from before fits the
/// place alone, `b = 1/n` (the same filter of degree 0).
///
/// The loop takes every tick it is given, so it is private: a tick some periods from its
/// prediction can turn the period estimate negative. [`Ticks`](crate::Ticks) gives it only
/// those within half a period, which keeps the estimate above zero.
#[derive(Clone, Debug)]
pub(crate) struct DelayLockedLoop {
    /// The first tick: `t0` and `t1` are seconds after it.
    epoch: Instant,
    t0: f64,
    t1: f64,
    e2: f64,
    b: f64,
    c: f64,
    /// The ticks the loop has been given since it started, the first included.
    seen: u32,
    /// The period is from before the loop started: the first ticks find the place alone.
    period_known: bool,
}

impl DelayLockedLoop {
    /// Creates a loop of `bandwidth` from a tick at `first` and the nominal `period`, which
    /// predicts the next tick one period later.
    ///
    /// `None` if `period` is not finite and longer than zero.
    #[must_use]
    pub(crate) fn new(bandwidth: PositiveHz, first: Instant, period: Seconds) -> Option<Self> {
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
            seen: 1,
            period_known: false,
        };
        new.set_bandwidth(bandwidth);
        Some(new)
    }

    /// As [`new`](Self::new), for a `period` measured before `first`, which the first ticks
    /// do not measure anew.
    pub(crate) fn resume(bandwidth: PositiveHz, first: Instant, period: Seconds) -> Option<Self> {
        let mut new = Self::new(bandwidth, first, period)?;
        new.period_known = true;
        Some(new)
    }

    /// Changes the bandwidth, with coefficients for the present period estimate. The
    /// prediction and the estimate stay.
    pub(crate) fn set_bandwidth(&mut self, bandwidth: PositiveHz) {
        let omega = (2.0 * PI * bandwidth.get() * self.e2).min(MAX_OMEGA);
        self.b = SQRT_2 * omega;
        self.c = omega * omega;
    }

    /// Takes a tick that arrived at `at` and returns its residual `e`: how long after its
    /// predicted time it came, negative if before.
    ///
    /// The filtered time of this tick is `at` less the residual.
    pub(crate) fn tick(&mut self, at: Instant) -> Seconds {
        let e = self.residual(at).get();
        self.seen = self.seen.saturating_add(1);
        let (b, c) = self.gains();
        self.t1 += b * e + self.e2;
        self.e2 += c * e;
        self.t0 = self.t1 - self.e2;
        Seconds::new(e)
    }

    /// `b` and `c` for the latest tick: the bandwidth's, or the growing memory's while those
    /// are larger.
    fn gains(&self) -> (f64, f64) {
        let n = f64::from(self.seen);
        if self.period_known {
            (self.b.max(1.0 / n), self.c)
        } else {
            (self.b.max(4.0 / n), self.c.max(6.0 / (n * (n + 1.0))))
        }
    }

    /// Returns the period estimate, `e2`.
    #[must_use]
    pub(crate) fn period(&self) -> Seconds {
        Seconds::new(self.e2)
    }

    /// Returns where `at` is between the latest tick and the next, in periods after the
    /// latest one's filtered time `t0`: `(at - t0) / (t1 - t0)`.
    ///
    /// It is past 1 once the next tick is overdue and negative before `t0`.
    #[must_use]
    pub(crate) fn phase(&self, at: Instant) -> f64 {
        let span = self.t1 - self.t0;
        let span = if span > 0.0 { span } else { self.e2 };
        (self.since_epoch(at) - self.t0) / span
    }

    /// The residual a tick at `at` would have.
    pub(crate) fn residual(&self, at: Instant) -> Seconds {
        Seconds::new(self.since_epoch(at) - self.t1)
    }

    /// Takes the phase from a tick at `at`: its filtered time is its arrival. The period and
    /// the bandwidth stay, and the ticks after it find the place anew.
    pub(crate) fn anchor(&mut self, at: Instant) {
        self.epoch = at;
        self.t0 = 0.0;
        self.t1 = self.e2;
        self.seen = 1;
        self.period_known = true;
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

#[cfg(test)]
mod tests;
