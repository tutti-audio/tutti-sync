//! The correction of the transport's position by its tempo: a proportional and integral
//! controller from the position error, in seconds of song, to the fraction the tempo is
//! raised by.

/// The proportional gain, per second: an error of 10 ms raises the tempo by 1 %.
const PROPORTIONAL: f64 = 1.0;
/// The integral gain, per second squared. With [`PROPORTIONAL`] the loop `s^2 + s + 0.5` is
/// damped at `1 / sqrt 2`.
const INTEGRAL: f64 = 0.5;
/// The most the tempo is raised or lowered by.
const LIMIT: f64 = 0.02;
/// The error under which the integral always accumulates, in seconds.
const NEAR: f64 = 0.010;

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Trim {
    integral: f64,
    previous: Option<f64>,
}

impl Trim {
    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }

    /// The fraction to raise the tempo by for the `error`, `elapsed` seconds after the last
    /// call. The source ahead of the transport is positive.
    ///
    /// The integral accumulates only while the correction is inside the limit, and then when
    /// the error is under 10 ms or is not shrinking: a start's large error, which the
    /// proportional part is closing, does not wind it up, and a steady rate the proportional
    /// part cannot close is still taken in.
    pub(crate) fn update(&mut self, error: f64, elapsed: f64) -> f64 {
        let inside = (PROPORTIONAL * error + self.integral).abs() < LIMIT;
        let stuck = self
            .previous
            .is_some_and(|previous| error * previous > 0.0 && error.abs() >= previous.abs());
        if inside && (error.abs() < NEAR || stuck) {
            self.integral = (self.integral + INTEGRAL * error * elapsed).clamp(-LIMIT, LIMIT);
        }
        self.previous = Some(error);
        (PROPORTIONAL * error + self.integral).clamp(-LIMIT, LIMIT)
    }
}
