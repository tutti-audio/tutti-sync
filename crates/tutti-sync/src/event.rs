use tutti_ump::Instant;
use tutti_units::{Beat, Bpm};

/// What a reader of one source's messages says of it, for [`Follower::source`](crate::Follower::source).
///
/// Beats are the source's own, counted from where it started. Instants are those of the input.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SourceEvent {
    /// The source began to play, or began again from another place: at `at` it was at `beat`.
    /// For MIDI Clock, the first Timing Clock after a Start or Continue.
    Start {
        /// When it was there.
        at: Instant,
        /// Where it started.
        beat: Beat,
    },
    /// A reading of a source.
    Timing {
        /// The instant of the reading.
        at: Instant,
        /// Where the source was, or `None` if it does not roll or its place is not known yet.
        /// `Some` means it rolls; [`Stop`](Self::Stop) says that it no longer does.
        beat: Option<Beat>,
        /// Its tempo, or `None` before it has one.
        tempo: Option<Bpm>,
        /// Whether the reading is from a locked source.
        locked: bool,
    },
    /// The source stopped.
    Stop {
        /// When it did.
        at: Instant,
        /// Where it stopped, if known.
        beat: Option<Beat>,
    },
    /// A source that is not rolling moved: a Song Position Pointer.
    Locate {
        /// Where it now is.
        beat: Beat,
    },
    /// A rolling source went silent without a stop.
    Lost {
        /// When it was taken for lost.
        at: Instant,
    },
}
