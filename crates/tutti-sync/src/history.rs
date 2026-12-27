//! What a correction leaves of the tempo map: the part already played stays as it was.
//!
//! Whatever is placed by the seconds since a beat, as a clip at recording speed is, stays put
//! only if the seconds between two beats already played do not change. So a new tempo is joined
//! on at the playhead, and the points before it pile up, one for each correction. Past
//! [`POINTS`] of them, two stretches of the older ones are merged into one of the same length in
//! seconds. That moves no beat outside the two, and those inside by no more than the bound kept
//! here. Only the points that corrections added are merged, not those of the app's map.

use alloc::vec::Vec;
use tutti_timeline::tutti_tempo::{TempoMap, TempoPoint, Transition};
use tutti_units::{Beat, BeatDuration, Bpm};

/// The most points of corrections a map keeps before the playhead.
const POINTS: usize = 1024;
/// How many of the latest of them are never merged: 128 s of corrections 250 ms apart.
const EXACT: usize = 512;
/// Beats closer than this are one.
const SAME: f64 = 1e-9;

/// The least change of tempo worth a command, in beats per minute.
const TEMPO_STEP: f64 = 0.01;

/// The points that corrections added to a map since it last started anew.
#[derive(Clone, Debug, Default)]
pub(crate) struct Past {
    /// The beat of each, sorted, with the most a beat in the stretch it starts is out of place,
    /// in seconds: zero until it is merged.
    added: Vec<(Beat, f64)>,
}

impl Past {
    /// Forgets the points, as a map that starts anew has none of them.
    pub(crate) fn clear(&mut self) {
        self.added.clear();
    }

    /// The map that is `played` before the beat `from` and `next` from there on. `None` if
    /// that is not a map a [`TempoMap`] can be.
    pub(crate) fn join(
        &mut self,
        played: &TempoMap,
        from: Beat,
        next: &TempoMap,
    ) -> Option<TempoMap> {
        let original = played.points();
        let count = original.partition_point(|point| point.beat.get() < from.get() - SAME);
        let mut points: Vec<TempoPoint> = original[..count].to_vec();
        for (index, point) in points.iter_mut().enumerate() {
            let Some(after) = original.get(index + 1) else {
                // The last point of the map is a step.
                continue;
            };
            // A ramp that reaches past `from` ends there, at the tempo it has there.
            let cut = after.beat.get() > from.get() + SAME;
            if let Transition::RampTime { end } | Transition::RampBeats { end } =
                &mut point.transition
            {
                *end = Some(if cut && index + 1 == count {
                    played.tempo_at(from)
                } else {
                    end.unwrap_or(after.tempo)
                });
            }
        }
        // Those from `from` on go, and those of a map that was refused are not in this one.
        self.added.retain(|(beat, _)| {
            beat.get() < from.get() - SAME && index_of(&points, *beat).is_some()
        });
        while self.added.len() >= POINTS && self.merge(played, &mut points) {}
        if points.is_empty() {
            return Some(next.clone());
        }
        self.added.push((from, 0.0));
        points.extend(rest(next, from));
        TempoMap::new(points).ok()
    }

    /// Merges the two neighbouring stretches of corrections, older than the latest [`EXACT`],
    /// that moves the beats in them least, and says whether it did.
    fn merge(&mut self, played: &TempoMap, points: &mut Vec<TempoPoint>) -> bool {
        let seconds = |beat: Beat| played.seconds_at(beat).get();
        let middle = |a: Beat, b: Beat| a + BeatDuration::new((b - a).get() * 0.5);
        let older = self.added.len().saturating_sub(EXACT);
        let best = (1..older)
            .filter_map(|place| {
                let [(left, first), (here, second)] = [self.added[place - 1], self.added[place]];
                let index = index_of(points, here)?;
                // Both stretches are corrections': no point of the app's map lies between.
                if index == 0 || points[index - 1].beat != left {
                    return None;
                }
                let right = points.get(index + 1)?.beat;
                let (start, end) = (seconds(left), seconds(right));
                let rate = (end - start) / (right - left).get();
                let off = |beat: Beat| (seconds(beat) - start - (beat - left).get() * rate).abs();
                let moved = [middle(left, here), here, middle(here, right)]
                    .into_iter()
                    .fold(0.0, |most, beat| off(beat).max(most));
                Some((place, index, moved + first.max(second), 60.0 / rate))
            })
            .min_by(|a, b| a.2.total_cmp(&b.2));
        let Some((place, index, moved, tempo)) = best else {
            return false;
        };
        let Some(tempo) = Bpm::new(tempo) else {
            return false;
        };
        points.remove(index);
        points[index - 1] = TempoPoint::step(points[index - 1].beat, tempo);
        self.added.remove(place);
        self.added[place - 1].1 = moved;
        true
    }
}

/// Where the point on `beat` is in `points`, which are sorted by beat.
fn index_of(points: &[TempoPoint], beat: Beat) -> Option<usize> {
    points
        .binary_search_by(|point| point.beat.get().total_cmp(&beat.get()))
        .ok()
}

/// The points of `map` from the beat `from` on, the first of them on `from`.
fn rest(map: &TempoMap, from: Beat) -> impl Iterator<Item = TempoPoint> {
    let points = map.points();
    let next = points.partition_point(|point| point.beat.get() <= from.get() + SAME);
    let here = points[next.saturating_sub(1)];
    let first = TempoPoint {
        beat: from,
        tempo: map.tempo_at(Beat::new(from.get().max(here.beat.get()))),
        transition: here.transition,
    };
    core::iter::once(first).chain(points[next..].iter().copied())
}

/// Whether `a` and `b` are the same from the beat `from` on, but for tempos too close to be
/// worth a command.
pub(crate) fn is_near(a: &TempoMap, b: &TempoMap, from: Beat) -> bool {
    let tempo = |a: Bpm, b: Bpm| a.abs_diff(b) < TEMPO_STEP;
    let transition = |a: Transition, b: Transition| match (a, b) {
        (Transition::Step, Transition::Step) => true,
        (Transition::RampTime { end: a }, Transition::RampTime { end: b })
        | (Transition::RampBeats { end: a }, Transition::RampBeats { end: b }) => match (a, b) {
            (Some(a), Some(b)) => tempo(a, b),
            (a, b) => a == b,
        },
        _ => false,
    };
    // A step to a tempo too close to the one before is not a change.
    let changes = |map| {
        let mut last: Option<TempoPoint> = None;
        rest(map, from).filter(move |point| {
            let same = last.is_some_and(|last| {
                last.transition == Transition::Step
                    && point.transition == Transition::Step
                    && tempo(last.tempo, point.tempo)
            });
            if !same {
                last = Some(*point);
            }
            !same
        })
    };
    let (mut a, mut b) = (changes(a), changes(b));
    loop {
        match (a.next(), b.next()) {
            (None, None) => return true,
            (Some(a), Some(b))
                if a.beat == b.beat
                    && tempo(a.tempo, b.tempo)
                    && transition(a.transition, b.transition) => {}
            _ => return false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tutti_units::Seconds;

    /// Corrections a quarter second apart, for `hours`, to the tempo `tempo` gives each from
    /// its number and the beats the transport is behind a source at 150 bpm: the
    /// most a beat is out of place for the latest [`EXACT`] corrections, and for all.
    fn follow(hours: f64, mut tempo: impl FnMut(u64, f64) -> f64) -> (f64, f64, usize) {
        let count = (hours * 14_400.0) as u64;
        let mut past = Past::default();
        let mut map = TempoMap::constant(Bpm::new(150.0).unwrap());
        let mut beats = Vec::new();
        let (mut recent, mut all) = (0.0_f64, 0.0_f64);
        for n in 0..count {
            let beat = map.beat_at_seconds(Seconds::new(map.seconds_at(last(&beats)).get() + 0.25));
            let beat = if n == 0 { Beat::ZERO } else { beat };
            let behind = n as f64 * 0.25 * 2.5 - beat.get();
            let next = TempoMap::constant(Bpm::new(tempo(n, behind)).unwrap());
            if n > 0 {
                map = past.join(&map, beat, &next).unwrap();
            }
            beats.push(beat);
            if n % 1_999 == 0 || n + 1 == count {
                let now = map.seconds_at(beat).get();
                for (k, &start) in beats.iter().enumerate() {
                    let real = (n - k as u64) as f64 * 0.25;
                    let off = (now - map.seconds_at(start).get() - real).abs();
                    all = all.max(off);
                    if n - (k as u64) < EXACT as u64 {
                        recent = recent.max(off);
                    }
                }
                // The whole of what was played takes the time it did.
                let whole = map.seconds_at(beat).get() - n as f64 * 0.25;
                assert!(whole.abs() < 1e-6, "{whole}");
            }
        }
        (recent, all, map.points().len())
    }

    fn last(beats: &[Beat]) -> Beat {
        beats.last().copied().unwrap_or(Beat::ZERO)
    }

    /// Uniform in -1 to 1, by xorshift64.
    fn noise() -> impl FnMut() -> f64 {
        let mut x = 0x9e37_79b9_7f4a_7c15_u64;
        move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 11) as f64 / (1_u64 << 52) as f64 - 1.0
        }
    }

    /// Half an hour of a clock that jitters by 0.07 % about one tempo: the map stays short,
    /// the latest corrections are exact, and an older beat is less than a millisecond out.
    #[test]
    fn a_long_past_is_merged_without_moving_much() {
        let mut noise = noise();
        let (recent, all, points) = follow(0.5, |_, behind| {
            150.0 * (1.0 + (behind * 0.4).clamp(-0.02, 0.02)) + 0.1 * noise()
        });
        assert!(points > POINTS / 2 && points <= POINTS + 1, "{points}");
        assert!(recent < 1e-6, "{recent}");
        assert!(all < 1e-3, "{all}");
    }

    /// An app map of `count` points, a beat apart.
    fn dense(count: u32) -> TempoMap {
        TempoMap::new((0..count).map(|n| {
            let tempo = Bpm::new(100.0 + f64::from(n % 40)).unwrap();
            TempoPoint::step(Beat::new(f64::from(n)), tempo)
        }))
        .unwrap()
    }

    /// The first correction over a large map of the app's leaves all its points: none of them
    /// is a correction's, so there is nothing to merge.
    #[test]
    fn the_points_of_the_apps_map_are_not_merged() {
        let app = dense(6_000);
        let next = TempoMap::constant(Bpm::new(90.0).unwrap());
        let mut past = Past::default();
        let map = past.join(&app, Beat::new(5_999.5), &next).unwrap();
        assert_eq!(map.points()[..6_000], *app.points());
        assert_eq!(map.points().len(), 6_001);
    }

    /// Corrections after a large map of the app's: the app's points stay, and only those of
    /// corrections are bounded.
    #[test]
    fn corrections_are_bounded_beside_a_large_app_map() {
        let app = dense(2_000);
        let mut past = Past::default();
        let mut map = app.clone();
        for n in 0..1_200 {
            let tempo = Bpm::new(90.0 + f64::from(n % 3)).unwrap();
            let beat = Beat::new(1_999.5 + f64::from(n));
            map = past.join(&map, beat, &TempoMap::constant(tempo)).unwrap();
        }
        assert_eq!(map.points()[..2_000], *app.points());
        assert!(map.points().len() <= 2_000 + POINTS + 1);
        assert!(past.added.len() <= POINTS);
    }
}
