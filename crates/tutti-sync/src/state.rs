//! Where the follower is with its source, and what each event makes of that.
//!
//! A method that answers `true` says that there is a new goal, which is acted on though the
//! latest commands have not taken effect.

use crate::event::Position;
use crate::trim::Trim;
use tutti_midi1::Instant;
use tutti_timeline::LocateId;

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

/// The move of a rolling transport to where a new tempo map puts a silent source. A rolling
/// transport is at no one place to compare with, so the move is seen done when the transport has
/// made a move since it was given.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Relocation {
    /// Not given yet.
    Wanted,
    /// Given while `before` was the id of the transport's latest move.
    Given { before: LocateId },
}

/// How a rolling transport is kept on the source. It begins anew each time the transport starts
/// to roll with it, and at each move.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Correction {
    pub(crate) trim: Trim,
    /// Since when the error has been past the slip limit.
    pub(crate) over: Option<Instant>,
    /// The position error at the last comparison, in seconds.
    pub(crate) error: Option<f64>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum State {
    /// The transport starts when the source does.
    Armed { joins: Joins, goal: Option<Halt> },
    /// The transport rolls with the source. The goal is the start position of a Start that is
    /// still to be acted on. `remapped` says that a new tempo map is: it moves the transport to
    /// the source's latest place.
    Rolling {
        goal: Option<Position>,
        remapped: bool,
        correction: Correction,
    },
    /// The source went silent and the transport rolls on. The goal is the one that rolling
    /// had not acted on, for when the source returns.
    Freewheeling {
        since: Instant,
        goal: Option<Position>,
        /// The move for a new tempo map that is not seen done.
        relocation: Option<Relocation>,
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
                let correction = match *self {
                    Self::Rolling { correction, .. } => correction,
                    _ => Correction::default(),
                };
                *self = Self::Rolling {
                    goal: Some(position),
                    remapped: false,
                    correction,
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
            // A move that was given and not seen done is left to the correction of a rolling
            // transport.
            &mut Self::Freewheeling {
                goal, relocation, ..
            } => {
                *self = Self::Rolling {
                    goal,
                    remapped: matches!(relocation, Some(Relocation::Wanted)),
                    correction: Correction::default(),
                };
            }
            Self::Rolling { .. } => {}
        }
    }

    /// The source stopped, at `position` if it says. `last` is its latest place: where a move
    /// for a new tempo map that is not seen done goes, if the source does not say.
    pub(crate) fn source_stops(
        &mut self,
        position: Option<Position>,
        last: Option<Position>,
    ) -> bool {
        match self {
            Self::Rolling { .. } | Self::Freewheeling { .. } => {
                let moves = matches!(
                    self,
                    Self::Rolling { remapped: true, .. }
                        | Self::Freewheeling {
                            relocation: Some(_),
                            ..
                        }
                );
                *self = Self::Armed {
                    joins: Joins::AnyReading,
                    goal: Some(Halt {
                        stop: true,
                        to: position.or(last.filter(|_| moves)),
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
        let &mut Self::Rolling { goal, remapped, .. } = self else {
            return false;
        };
        *self = Self::Freewheeling {
            since,
            goal,
            relocation: remapped.then_some(Relocation::Wanted),
        };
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
            *self = Self::Rolling {
                goal: None,
                remapped: false,
                correction: Correction::default(),
            };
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
    pub(crate) fn new_map(&mut self, rolls: bool, last: Option<Position>) {
        match self {
            Self::Rolling { remapped, .. } => *remapped = true,
            Self::Freewheeling { relocation, .. } => *relocation = Some(Relocation::Wanted),
            Self::Armed { goal, .. } if !rolls => {
                let halt = goal.get_or_insert(Halt {
                    stop: false,
                    to: None,
                });
                // A position that is a time is read by the new map as it is.
                halt.to = halt.to.or(last);
            }
            Self::Armed { .. } | Self::Disarmed { .. } => {}
        }
    }

    /// Whether a freewheeling transport is to be given the move for a new tempo map now.
    /// `latest_move` is the id of the transport's latest move where the commands go, and
    /// `pending` whether a command of the follower waits. Forgets a move that is seen done.
    pub(crate) fn relocates(&mut self, latest_move: LocateId, pending: bool) -> bool {
        let Self::Freewheeling { relocation, .. } = self else {
            return false;
        };
        match *relocation {
            Some(Relocation::Wanted) => {}
            Some(Relocation::Given { before }) if !pending => {
                if before != latest_move {
                    *relocation = None;
                    return false;
                }
            }
            Some(Relocation::Given { .. }) | None => return false,
        }
        *relocation = Some(Relocation::Given {
            before: latest_move,
        });
        true
    }
}
