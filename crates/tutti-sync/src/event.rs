use tutti_midi1::Instant;
use tutti_units::{Beat, Bpm, PlaybackRate, Seconds};

/// Where a source says it is: a beat of its song, or a time.
///
/// A *source* is the device that is followed.
///
/// # Examples
///
/// ```
/// use tutti_sync::Position;
/// use tutti_sync::tutti_units::{Beat, Seconds};
///
/// // MIDI Clock counts beats: the start of the third bar of four beats.
/// let song = Position::Song(Beat::new(8.0));
/// // A time code states a time: one minute into the song.
/// let time = Position::Time(Seconds::new(60.0));
/// assert_ne!(song, time);
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Position {
    /// A beat of the source's song, as MIDI Clock counts them.
    Song(Beat),
    /// A time from the start of the app's song, as a time code states it.
    Time(Seconds),
}

/// A source's position and pace at one instant.
///
/// Which of the two it states says what kind of source it is. One that states a beat may tick while
/// it is stopped. One that states a time runs only while it plays.
///
/// See [`SourceEvent`] for an example.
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

/// One thing a source did or said: it started, stopped, moved, sent a reading or went silent.
///
/// A *reader* makes these from the source's messages, and you pass each to
/// [`Follower::source`](crate::Follower::source). The `tutti-sync-midi` crate has the readers for
/// MIDI. The instants are those of the input the messages arrive on.
///
/// # Examples
///
/// A source that starts at the top of its song at 120 bpm, then stops one beat later:
///
/// ```
/// use tutti_sync::{Position, Reading, SourceEvent};
/// use tutti_sync::tutti_midi1::Instant;
/// use tutti_sync::tutti_units::{Beat, Bpm};
///
/// let at = Instant::from_micros(1_000_000);
/// let events = [
///     SourceEvent::Start { at, position: Position::Song(Beat::ZERO) },
///     SourceEvent::Timing {
///         at,
///         reading: Reading::Song { beat: Some(Beat::ZERO), tempo: Bpm::new(120.0) },
///         locked: true,
///     },
///     SourceEvent::Stop {
///         at: Instant::from_micros(1_500_000),
///         position: Some(Position::Song(Beat::new(1.0))),
///     },
/// ];
/// # assert_eq!(events.len(), 3);
/// ```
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
