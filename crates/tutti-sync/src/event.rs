use tutti_ump::Instant;
use tutti_units::{Beat, Bpm, PlaybackRate, Seconds};

/// Where a source says it is, in its own terms.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Position {
    /// A beat of the source's song, as MIDI Clock counts them.
    Song(Beat),
    /// A time from the start of the app's song, as a time code states it.
    Time(Seconds),
}

/// A source's position and pace at one instant. Which of the two it states says what kind of
/// source it is: one that states a beat may tick while stopped, and one that states a time runs
/// only while it plays.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Reading {
    /// Beats and a tempo.
    Song {
        /// Where the source was, or `None` if it does not roll or its place is not known yet.
        /// `Some` means it rolls; [`SourceEvent::Stop`] says that it no longer does.
        beat: Option<Beat>,
        /// Its tempo, or `None` before it has one.
        tempo: Option<Bpm>,
    },
    /// A time and a speed.
    Time {
        /// Where the source was, or `None` if its place is not known yet.
        time: Option<Seconds>,
        /// How fast it runs against its own nominal rate, or `None` before that is measured.
        speed: Option<PlaybackRate>,
    },
}

/// What a reader of one source's messages says of it, for [`Follower::source`](crate::Follower::source).
///
/// Instants are those of the input.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SourceEvent {
    /// The source began to play, or began again from another place: at `at` it was at
    /// `position`. For MIDI Clock, the first Timing Clock after a Start or Continue.
    Start {
        /// When it was there.
        at: Instant,
        /// Where it started.
        position: Position,
    },
    /// A reading of a source.
    Timing {
        /// The instant of the reading.
        at: Instant,
        /// What was read.
        reading: Reading,
        /// Whether the reading is from a locked source.
        locked: bool,
    },
    /// The source stopped.
    Stop {
        /// When it did.
        at: Instant,
        /// Where it stopped, if known.
        position: Option<Position>,
    },
    /// A source that is not rolling moved.
    Locate {
        /// Where it now is.
        position: Position,
    },
    /// A rolling source went silent without a stop.
    Lost {
        /// When it was taken for lost.
        at: Instant,
    },
}
