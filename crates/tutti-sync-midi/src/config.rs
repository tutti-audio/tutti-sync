//! What a [`DeviceFollower`](crate::DeviceFollower) follows, and how.

use tutti_sync::FollowSettings;
use tutti_ump::Group;
use tutti_universal_sysex::Recipient;
use tutti_universal_sysex::mtc::Labels;

use crate::{MIDI_CLOCK_FOLLOW, TIME_CODE_FOLLOW};

/// What a [`DeviceFollower`](crate::DeviceFollower) follows, and how.
///
/// The port is not in it: you open it, and pass on what it sends.
///
/// With the `serde` feature it can be saved. A `control` of `None` is left out of what is saved.
///
/// # Examples
///
/// A tape whose song starts at one hour, which is also to be driven:
///
/// ```
/// use tutti_sync_midi::{FollowConfig, MachineControl};
/// use tutti_sync_midi::tutti_ump::Group;
/// use tutti_sync_midi::tutti_universal_sysex::{DeviceId, Recipient};
/// use tutti_sync_midi::tutti_universal_sysex::mtc::Labels;
///
/// let start = Labels { hours: 1, minutes: 0, seconds: 0, frames: 0 };
/// let mut config = FollowConfig::time_code(start);
/// let tape = Recipient::Device(DeviceId::new(5).unwrap());
/// config.control = Some(MachineControl::new(tape, Group::MIN));
/// ```
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub struct FollowConfig {
    /// What the device sends.
    pub source: FollowSource,
    /// The delay of the input, and what a silent device means.
    pub settings: FollowSettings,
    /// Where to send what the app asks of the device, or `None` if it is not driven.
    ///
    /// The messages come from [`DeviceFollower::outgoing`](crate::DeviceFollower::outgoing). You
    /// choose the port they are sent to, which need not be the one that is followed.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub control: Option<MachineControl>,
}

impl FollowConfig {
    /// Creates the configuration to follow MIDI Clock, with [`MIDI_CLOCK_FOLLOW`].
    ///
    /// [`DeviceFollower`](crate::DeviceFollower) has an example.
    #[must_use]
    pub const fn midi_clock() -> Self {
        Self {
            source: FollowSource::MidiClock,
            settings: MIDI_CLOCK_FOLLOW,
            control: None,
        }
    }

    /// Creates the configuration to follow MIDI Time Code, with [`TIME_CODE_FOLLOW`]. `start` is
    /// the time code at beat 0.
    ///
    /// [`FollowConfig`] has an example.
    #[must_use]
    pub const fn time_code(start: Labels) -> Self {
        Self {
            source: FollowSource::TimeCode { start },
            settings: TIME_CODE_FOLLOW,
            control: None,
        }
    }
}

/// What a device that is followed sends.
///
/// # Examples
///
/// ```
/// use tutti_sync_midi::{FollowConfig, FollowSource};
///
/// assert_eq!(FollowConfig::midi_clock().source, FollowSource::MidiClock);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum FollowSource {
    /// MIDI Clock, with Start, Stop, Continue and Song Position Pointer. It states beats.
    MidiClock,
    /// MIDI Time Code: Quarter Frames, Full Messages, and the NAK that says the time code stopped.
    /// It states a time.
    TimeCode {
        /// The time code at beat 0.
        start: Labels,
    },
}

/// Where the Machine Control for a followed device goes.
///
/// Play is DEFERRED PLAY and stop is STOP (RP-013). A device that follows time code is located
/// with LOCATE \[TARGET\], at the rate its time code last stated. A MIDI Clock source states no
/// time code, so it is located with a Song Position Pointer instead, to the nearest sixteenth
/// (MIDI 1.0 p.29). [`DeviceFollower::outgoing`](crate::DeviceFollower::outgoing) says when.
///
/// Many drum machines answer only MIDI Start and Stop, not Machine Control. Such a device is
/// followed, but a play or stop sent to it does nothing.
///
/// No answer is asked for, so a message that is lost after it was sent is not noticed (RP-013,
/// "Open Loop vs. Closed Loop").
///
/// # Examples
///
/// Every device on the first group:
///
/// ```
/// use tutti_sync_midi::MachineControl;
/// use tutti_sync_midi::tutti_ump::Group;
/// use tutti_sync_midi::tutti_universal_sysex::Recipient;
///
/// let control = MachineControl::new(Recipient::AllCall, Group::MIN);
/// assert_eq!(control.group, Group::MIN);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub struct MachineControl {
    /// The device the messages are for.
    pub to: Recipient,
    /// The group the packets are sent on.
    pub group: Group,
}

impl MachineControl {
    /// Creates the settings to drive the device `to` on `group`.
    ///
    /// [`MachineControl`] has an example.
    #[must_use]
    pub const fn new(to: Recipient, group: Group) -> Self {
        Self { to, group }
    }
}
