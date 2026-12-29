//! What the events have said of the source.

use crate::event::Position;
use tutti_midi1::Instant;
use tutti_timeline::tutti_tempo::TempoMap;
use tutti_units::{Beat, Bpm, PlaybackRate};

/// Whether the position of a source that rolls is moved to when the transport is too far off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Place {
    Known,
    /// It went silent as it rolled and is heard again, but no reading since was locked: its
    /// position is not moved to. A Start or a Stop ends that, as it says what the source does.
    Finding,
}

/// Whether the source moves, with what was last read of it while it does.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) enum Motion {
    /// It does not roll, as far as is known.
    #[default]
    Stopped,
    /// It rolls: at `read` it was at `position`.
    Rolling {
        read: Instant,
        position: Position,
        place: Place,
    },
    /// It went silent while it rolled, after it was last read.
    Lost { read: Instant, position: Position },
}

/// The kind of source, by what it states, and the latest pace it gave.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Pace {
    /// It states beats, and sets the tempo.
    Song { tempo: Option<Bpm> },
    /// It states a time, so the app's tempo map places it, and it runs only while it plays.
    Time { speed: Option<PlaybackRate> },
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Source {
    pub(crate) motion: Motion,
    /// The latest position it stated, rolling or not.
    pub(crate) last: Option<Position>,
    pub(crate) locked: bool,
    pub(crate) pace: Pace,
}

impl Default for Source {
    fn default() -> Self {
        Self {
            motion: Motion::Stopped,
            last: None,
            locked: false,
            pace: Pace::Song { tempo: None },
        }
    }
}

impl Motion {
    /// The latest reading of a source that rolls, silent or not.
    pub(crate) fn reading(self) -> Option<(Instant, Position)> {
        match self {
            Self::Stopped => None,
            Self::Rolling { read, position, .. } | Self::Lost { read, position } => {
                Some((read, position))
            }
        }
    }

    /// It was read at `position`, so it rolls.
    pub(crate) fn read(&mut self, read: Instant, position: Position, locked: bool) {
        let place = match *self {
            _ if locked => Place::Known,
            Self::Stopped => Place::Known,
            Self::Rolling { place, .. } => place,
            Self::Lost { .. } => Place::Finding,
        };
        *self = Self::Rolling {
            read,
            position,
            place,
        };
    }

    /// Whether it rolls at a place that is moved to.
    pub(crate) fn is_known(self) -> bool {
        matches!(
            self,
            Self::Rolling {
                place: Place::Known,
                ..
            }
        )
    }

    pub(crate) fn is_rolling(self) -> bool {
        matches!(self, Self::Rolling { .. })
    }
}

impl Source {
    /// Takes note of a position it stated, and so of which kind of source it is.
    pub(crate) fn states(&mut self, position: Position) {
        self.last = Some(position);
        match (position, self.pace) {
            (Position::Song(_), Pace::Time { .. }) => self.pace = Pace::Song { tempo: None },
            (Position::Time(_), Pace::Song { .. }) => self.pace = Pace::Time { speed: None },
            _ => {}
        }
    }

    /// It went silent, which says nothing of a source that does not roll. Returns whether it
    /// did roll.
    pub(crate) fn lose(&mut self) -> bool {
        let Some((read, position)) = self.motion.reading() else {
            return false;
        };
        self.motion = Motion::Lost { read, position };
        true
    }

    pub(crate) fn is_timed(&self) -> bool {
        matches!(self.pace, Pace::Time { .. })
    }

    /// How far this source, at `position`, is ahead of the beat `here`: in beats, and in
    /// seconds at its pace. `None` while it has given no tempo.
    pub(crate) fn lead(
        &self,
        map: &TempoMap,
        position: Position,
        here: Beat,
    ) -> Option<(f64, f64)> {
        let ahead = position.beat(map).get() - here.get();
        let seconds = match position {
            Position::Song(_) => {
                let Pace::Song { tempo } = self.pace else {
                    return None;
                };
                ahead * 60.0 / tempo?.get()
            }
            Position::Time(time) => (time.get() - map.seconds_at(here).get()) / self.speed().get(),
        };
        Some((ahead, seconds))
    }

    /// The speed a time source is read on at.
    pub(crate) fn speed(&self) -> PlaybackRate {
        match self.pace {
            Pace::Time { speed: Some(speed) } => speed,
            Pace::Time { speed: None } | Pace::Song { .. } => PlaybackRate::UNITY,
        }
    }

    /// The tempo map that carries the transport at this source's pace, raised by the fraction
    /// `raise`, or `None` while a source that states beats has given no tempo.
    ///
    /// For a time source that is the app's `map`, at the source's speed while it rolls. A
    /// speed that takes a tempo of the map out of range leaves the map as it is, and the slip
    /// rule keeps the position.
    pub(crate) fn tempo_map(&self, map: &TempoMap, raise: f64, rolling: bool) -> Option<TempoMap> {
        match self.pace {
            Pace::Time { .. } => {
                let factor = if rolling {
                    self.speed().get() * (1.0 + raise)
                } else {
                    1.0
                };
                let scaled = map.scaled(PlaybackRate::clamped(factor));
                Some(scaled.unwrap_or_else(|_| map.clone()))
            }
            Pace::Song { tempo } => {
                let tempo = Bpm::new(tempo?.get() * (1.0 + raise))?;
                Some(TempoMap::constant(tempo))
            }
        }
    }
}

impl Position {
    /// The beat it is at: by the app's `map` for a time.
    pub(crate) fn beat(self, map: &TempoMap) -> Beat {
        match self {
            Self::Song(beat) => beat,
            Self::Time(time) => map.beat_at_seconds(time),
        }
    }
}
