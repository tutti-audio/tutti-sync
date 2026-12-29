//! Where the follower is with its source, and what each event makes of that.
//!
//! A method that answers `true` says that there is a new goal, which is acted on though the
//! latest commands have not taken effect.

use crate::event::Position;
use tutti_midi1::Instant;

/// Which news of a rolling source an armed follower joins it on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Joins {
    /// Any reading of its place.
    AnyReading,
    /// A Start only, after a freewheel ended: the ticks of a stopped source are not heeded.
    /// A Stop, and a reading of a source that states a time, make it any reading again.
    StartOnly,
}

/// A position the transport is to be brought to while it does not roll.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Halt {
    /// Whether a rolling transport is to be stopped for it.
    pub(crate) stop: bool,
    pub(crate) to: Option<Position>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum State {
    /// The transport starts when the source does.
    Armed { joins: Joins, goal: Option<Halt> },
    /// The transport rolls with the source. The goal is the start position of a Start, or the
    /// place a new tempo map gave, that is still to be acted on.
    Rolling { goal: Option<Position> },
    /// The source went silent and the transport rolls on. The goal is the one that rolling
    /// had not acted on, for when the source returns.
    Freewheeling {
        since: Instant,
        goal: Option<Position>,
    },
    /// The user stopped: no start is followed until the app's Play.
    Disarmed { joins: Joins, goal: Option<Halt> },
}

impl Default for State {
    fn default() -> Self {
        Self::Armed {
            joins: Joins::AnyReading,
            goal: None,
        }
    }
}

impl State {
    /// The source started, at `position`.
    pub(crate) fn source_starts(&mut self, position: Position) -> bool {
        match self {
            Self::Disarmed { joins, .. } => {
                *joins = Joins::AnyReading;
                false
            }
            _ => {
                *self = Self::Rolling {
                    goal: Some(position),
                };
                true
            }
        }
    }

    /// The source was read at a place, which is a time if `timed`. A time is stated only while
    /// it plays; a beat may be a clock sent while stopped, after a Stop that was not heard.
    pub(crate) fn source_reads(&mut self, timed: bool) {
        match self {
            Self::Armed { joins, .. } | Self::Disarmed { joins, .. } => {
                if timed {
                    *joins = Joins::AnyReading;
                }
            }
            &mut Self::Freewheeling { goal, .. } => *self = Self::Rolling { goal },
            Self::Rolling { .. } => {}
        }
    }

    /// The source stopped, at `position` if it says.
    pub(crate) fn source_stops(&mut self, position: Option<Position>) -> bool {
        match self {
            Self::Rolling { .. } | Self::Freewheeling { .. } => {
                *self = Self::Armed {
                    joins: Joins::AnyReading,
                    goal: Some(Halt {
                        stop: true,
                        to: position,
                    }),
                };
                true
            }
            Self::Armed { joins, goal } => {
                *joins = Joins::AnyReading;
                if position.is_none() {
                    return false;
                }
                let stop = goal.is_some_and(|halt| halt.stop);
                *goal = Some(Halt { stop, to: position });
                true
            }
            Self::Disarmed { joins, .. } => {
                *joins = Joins::AnyReading;
                false
            }
        }
    }

    /// A source that does not roll, or is silent, moved to `position`.
    pub(crate) fn source_locates(&mut self, position: Position) -> bool {
        let Self::Armed { goal, .. } = self else {
            return false;
        };
        let stop = goal.is_some_and(|halt| halt.stop);
        *goal = Some(Halt {
            stop,
            to: Some(position),
        });
        true
    }

    /// The source, which rolled, was taken for lost at `since`.
    pub(crate) fn source_lost(&mut self, since: Instant) -> bool {
        let &mut Self::Rolling { goal } = self else {
            return false;
        };
        *self = Self::Freewheeling { since, goal };
        true
    }

    /// The freewheel's time is over: stop, and go back to `to` if it is one.
    pub(crate) fn freewheel_over(&mut self, to: Option<Position>) {
        if matches!(self, Self::Freewheeling { .. }) {
            *self = Self::Armed {
                joins: Joins::StartOnly,
                goal: Some(Halt { stop: true, to }),
            };
        }
    }

    /// An armed follower joins a source that rolls, if it may.
    pub(crate) fn join(&mut self) {
        if let Self::Armed {
            joins: Joins::AnyReading,
            ..
        } = self
        {
            *self = Self::Rolling { goal: None };
        }
    }

    /// The app's Play.
    pub(crate) fn app_plays(&mut self) {
        if let &mut Self::Disarmed { joins, .. } = self {
            *self = Self::Armed { joins, goal: None };
        }
    }

    /// The app's Stop. `rolls` says whether the transport does, and so is to be stopped.
    pub(crate) fn app_stops(&mut self, rolls: bool) {
        let joins = match *self {
            Self::Armed { joins, .. } | Self::Disarmed { joins, .. } => joins,
            Self::Rolling { .. } | Self::Freewheeling { .. } => Joins::AnyReading,
        };
        let goal = rolls.then_some(Halt {
            stop: true,
            to: None,
        });
        *self = Self::Disarmed { joins, goal };
    }

    /// The app's tempo map changed under a source that states a time, so the source's latest
    /// place, `last`, is another beat now. `rolls` says whether the source rolls and is heard.
    /// A freewheeling follower moves there in its step.
    pub(crate) fn new_map(&mut self, rolls: bool, last: Option<Position>) {
        match self {
            Self::Rolling { goal } => *goal = goal.or(last),
            Self::Armed { goal, .. } if goal.is_none() && !rolls => {
                *goal = Some(Halt {
                    stop: false,
                    to: last,
                });
            }
            Self::Armed { .. } | Self::Freewheeling { .. } | Self::Disarmed { .. } => {}
        }
    }
}
