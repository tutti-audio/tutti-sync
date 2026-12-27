//! The settings `tutti-sync` follows MIDI's two timing sources with.

use core::num::NonZeroU32;

use tutti_sync::tutti_units::Seconds;
use tutti_sync::{FollowSettings, Freewheel, TickSettings};

/// MIDI Timing Clock, 24 to a quarter note: it locks after a quarter note and is lost after four
/// periods of silence, or 100 ms if that is longer. A period is from 2 ms to 200 ms, 12.5 to 1250
/// bpm.
pub const MIDI_CLOCK_TICKS: TickSettings = TickSettings::new(
    NonZeroU32::new(24).unwrap(),
    Seconds::new(0.002),
    Seconds::new(0.2),
    Seconds::new(0.1),
)
.unwrap();

/// Following MIDI Clock: no offset, and a freewheel of one second, since its stop is a message and
/// silence is a fault.
pub const MIDI_CLOCK_FOLLOW: FollowSettings = FollowSettings {
    offset: Seconds::new(0.0),
    freewheel: Freewheel::For(Seconds::new(1.0)),
};

/// Following a time code: no offset, and a freewheel of a quarter second, since silence is how a
/// source that sends no stop says it stopped.
pub const TIME_CODE_FOLLOW: FollowSettings = FollowSettings {
    offset: Seconds::new(0.0),
    freewheel: Freewheel::For(Seconds::new(0.25)),
};
