//! Time code against the app's origin, the time code at beat 0: the one conversion both ways.

use tutti_sync::tutti_units::Seconds;
use tutti_universal_sysex::mtc::{Labels, Rate, TimeCode};

/// The frames from midnight to `time`, counted, so that the labels drop-frame skips are none.
pub(crate) fn frames(time: TimeCode) -> i64 {
    i64::try_from(time.timecode().frame_count()).unwrap_or_default()
}

pub(crate) fn frame_seconds(rate: Rate) -> f64 {
    zero(rate).timecode().frame_rate().frame_period().get()
}

pub(crate) fn day(rate: Rate) -> i64 {
    i64::try_from(zero(rate).timecode().frame_rate().frames_per_day()).unwrap_or_default()
}

fn zero(rate: Rate) -> TimeCode {
    TimeCode::from_frame_count(0, rate)
}

/// The frames from midnight to `origin` at `rate`. Labels `rate` does not have are counted on
/// from the last one before them that it does.
pub(crate) fn origin_frames(origin: Labels, rate: Rate) -> i64 {
    let clamped = Labels {
        hours: origin.hours.min(23),
        minutes: origin.minutes.min(59),
        seconds: origin.seconds.min(59),
        frames: origin.frames.min(23),
    };
    // Every rate has the frames up to 23, so the clamped labels are some time code.
    let beyond = origin.frames.saturating_sub(clamped.frames);
    TimeCode::next_valid(rate, clamped).map_or(0, |time| frames(time) + i64::from(beyond))
}

/// The time from `origin` to `frames_from_midnight` at `rate`, the nearer way round midnight.
pub(crate) fn time(origin: Labels, frames_from_midnight: f64, rate: Rate) -> Seconds {
    let from_origin = wrap_frames(
        frames_from_midnight - origin_frames(origin, rate) as f64,
        day(rate),
    );
    Seconds::new(from_origin * frame_seconds(rate))
}

/// `frames` the nearer way round a day of `day` frames.
pub(crate) fn wrap_frames(frames: f64, day: i64) -> f64 {
    let day = day as f64;
    let turned = frames % day;
    if turned > day / 2.0 {
        turned - day
    } else if turned <= -day / 2.0 {
        turned + day
    } else {
        turned
    }
}
