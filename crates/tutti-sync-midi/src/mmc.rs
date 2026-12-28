use tutti_machine_control::{Config, ControlledDevice, Motion, Output, RecordCommand};
use tutti_sync::tutti_units::{Losses, Seconds};
use tutti_ump::Instant;
use tutti_universal_sysex::DeviceId;
use tutti_universal_sysex::Read;
use tutti_universal_sysex::machine_control::Speed;
use tutti_universal_sysex::mtc::Labels;

/// The reader keeps no time: the device is only given the one instant.
const NOW: Instant = Instant::from_micros(0);

/// What a controller asks of your program by MIDI Machine Control.
///
/// See [`MmcReader`] for an example.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub enum MmcRequest {
    /// STOP.
    Stop,
    /// PLAY or DEFERRED PLAY. A locate takes effect at once, so a DEFERRED PLAY behind one
    /// follows it directly.
    Play,
    /// PAUSE, which also follows a LOCATE with no DEFERRED PLAY behind it: a finished locate
    /// enters PAUSE (RP-013 p.29 note 4). Another one does not ask to play again.
    Pause,
    /// LOCATE \[TARGET\]: go to this time from the start of the app's song.
    Locate(Seconds),
    /// FAST FORWARD.
    FastForward,
    /// REWIND.
    Rewind,
    /// RECORD STROBE: punch in.
    RecordStrobe,
    /// RECORD EXIT: punch out.
    RecordExit,
    /// RECORD PAUSE.
    RecordPause,
    /// MMC RESET. The reader has left its groups.
    Reset,
}

/// Reads the buttons of a controller that speaks MIDI Machine Control, such as play and stop on a
/// remote control.
///
/// Give it each System Exclusive message of the input, and it returns [`MmcRequest`]s. Your program
/// acts on them as it sees fit. A message is for you if it is addressed to your *Device ID* (the
/// number that tells devices apart), to all devices (`7F`), or to a group you have been put in.
///
/// To send commands the other way, to the device you follow, use a
/// [`DeviceFollower`](crate::DeviceFollower).
///
/// # Examples
///
/// A DEFERRED PLAY for device 01:
///
/// ```
/// use tutti_sync_midi::{MmcReader, MmcRequest};
/// use tutti_sync_midi::tutti_ump::sysex7;
/// use tutti_sync_midi::tutti_universal_sysex::{DeviceId, read};
/// use tutti_sync_midi::tutti_universal_sysex::mtc::Labels;
///
/// let midnight = Labels { hours: 0, minutes: 0, seconds: 0, frames: 0 };
/// let mut reader = MmcReader::new(DeviceId::new(1).unwrap(), midnight);
///
/// let bytes = [0xF0, 0x7F, 0x01, 0x06, 0x03, 0xF7];
/// let message = read(sysex7::Message::try_from(&bytes[..]).unwrap());
/// assert!(reader.receive(&message).eq([MmcRequest::Play]));
/// ```
///
/// # Time code and Machine Control
///
/// If your program also follows time code from this controller, the time code drives the transport,
/// and the program does not act on these requests as well.
///
/// # Echoes
///
/// A command says where it goes and not where it came from. So a port that sends back what it is
/// given hands this reader your own commands, if they were addressed to it or to `7F`. The reader
/// keeps no record of what was sent and drops nothing by its age.
///
/// One rule needs no record: **what the user does is sent, and what is received is acted on and
/// never sent on.** So no loop sustains itself. Of an echo, Play and Stop change nothing and a
/// Locate repeats the place just gone to.
///
/// Either of two things removes the echo altogether: send to the other machine's own Device ID
/// rather than `7F`, one this reader does not have; or do not send to the port that echoes. Without
/// them one case is left: an echo that comes after a further command of the user's acts late. Play
/// and then Stop at once may start again, until the echo of the Stop.
///
/// # Specification
///
/// The commands are those of RP-013 (MIDI Machine Control). The reader answers nothing: this is
/// *open loop*, RP-013's Guideline Minimum Set #1. A controller that expects an answer takes the
/// loop for open after 2 s.
///
/// The reader is a [`ControlledDevice`] whose transport locates at once. A command string sent in
/// pieces with COMMAND SEGMENT is put together first. A command in error, or one the device does
/// not support, is counted: [`losses`](Self::losses).
#[derive(Debug)]
pub struct MmcReader {
    origin: Labels,
    device: ControlledDevice,
}

impl MmcReader {
    /// Creates a reader for the device `id`, whose locates are counted from the time code `origin`,
    /// the one at beat 0.
    ///
    /// Numbers of `origin` out of range are taken in: hours, minutes and seconds are clamped,
    /// frames counted on.
    ///
    /// See [`MmcReader`] for an example.
    #[must_use]
    pub fn new(id: DeviceId, origin: Labels) -> Self {
        Self {
            origin,
            // The record rules are the application's, so each record command is handed on.
            device: ControlledDevice::new(Config::new(id).with_record_commands()),
        }
    }

    /// Changes the time code at beat 0, which the locates from now on are counted from.
    ///
    /// Numbers of `origin` out of range are taken in: hours, minutes and seconds are clamped,
    /// frames counted on.
    ///
    /// # Examples
    ///
    /// The same LOCATE, to 2 seconds at 25 frames a second, before and after the change:
    ///
    /// ```
    /// use tutti_sync_midi::{MmcReader, MmcRequest};
    /// use tutti_sync_midi::tutti_ump::sysex7;
    /// use tutti_sync_midi::tutti_sync::tutti_units::Seconds;
    /// use tutti_sync_midi::tutti_universal_sysex::{DeviceId, read};
    /// use tutti_sync_midi::tutti_universal_sysex::mtc::Labels;
    ///
    /// let midnight = Labels { hours: 0, minutes: 0, seconds: 0, frames: 0 };
    /// let mut reader = MmcReader::new(DeviceId::new(1).unwrap(), midnight);
    ///
    /// // LOCATE [TARGET] 00:00:02:00; `0x20` marks 25 frames a second.
    /// let bytes = [0xF0, 0x7F, 0x01, 0x06, 0x44, 0x06, 0x01, 0x20, 0, 2, 0, 0, 0xF7];
    /// let message = read(sysex7::Message::try_from(&bytes[..]).unwrap());
    /// // A finished locate enters PAUSE (RP-013 p.29 note 4).
    /// let locate = |seconds| [MmcRequest::Locate(Seconds::new(seconds)), MmcRequest::Pause];
    /// assert!(reader.receive(&message).eq(locate(2.0)));
    ///
    /// reader.set_origin(Labels { seconds: 1, ..midnight });
    /// assert!(reader.receive(&message).eq(locate(1.0)));
    /// ```
    pub fn set_origin(&mut self, origin: Labels) {
        self.origin = origin;
    }

    /// Takes a System Exclusive message, as [`tutti_universal_sysex::read`] gives it, and returns
    /// what it asks, in the order of its commands.
    ///
    /// A message that is not a Machine Control Command, or is for another device, asks nothing.
    /// Every command of the message is carried out, as its requests are read or else when the
    /// iterator is dropped.
    ///
    /// See [`MmcReader`] for an example.
    pub fn receive<'a>(&'a mut self, message: &'a Read) -> MmcRequests<'a> {
        // A message refused for want of room is counted by the device.
        let _ = self.device.receive(message, NOW);
        MmcRequests { reader: self }
    }

    /// Returns the commands that were not carried out, as [`ControlledDevice::losses`] counts
    /// them: those in error or not supported, and those there was no room for. It does not go
    /// down.
    #[must_use]
    pub fn losses(&self) -> Losses {
        self.device.losses()
    }

    /// Takes what the device asks until it is a request.
    fn next_request(&mut self) -> Option<MmcRequest> {
        while let Some(output) = self.device.poll() {
            // The reader answers nothing, so what the device would send is dropped.
            let request = match output {
                Output::Move(Motion::Stop) => MmcRequest::Stop,
                Output::Move(Motion::Play) => MmcRequest::Play,
                Output::Move(Motion::Pause) => MmcRequest::Pause,
                Output::Move(Motion::FastForward) => MmcRequest::FastForward,
                Output::Move(Motion::Rewind) => MmcRequest::Rewind,
                Output::Move(Motion::Locate(target)) => {
                    self.device.set_position(target, Speed::STOPPED, NOW);
                    MmcRequest::Locate(target.seconds_since(self.origin))
                }
                Output::RecordCommand(RecordCommand::Strobe) => MmcRequest::RecordStrobe,
                Output::RecordCommand(RecordCommand::Exit) => MmcRequest::RecordExit,
                Output::RecordCommand(RecordCommand::Pause) => MmcRequest::RecordPause,
                Output::Reset => MmcRequest::Reset,
                _ => continue,
            };
            return Some(request);
        }
        None
    }
}

/// The requests of one message, in order, from [`MmcReader::receive`].
///
/// Those not taken are still carried out by the reader's device when this is dropped.
///
/// See [`MmcReader`] for an example.
#[derive(Debug)]
pub struct MmcRequests<'a> {
    reader: &'a mut MmcReader,
}

impl Iterator for MmcRequests<'_> {
    type Item = MmcRequest;

    fn next(&mut self) -> Option<MmcRequest> {
        self.reader.next_request()
    }
}

impl Drop for MmcRequests<'_> {
    fn drop(&mut self) {
        while self.reader.next_request().is_some() {}
    }
}
