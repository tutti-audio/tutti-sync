//! What is asked of the device: the messages that are due, what the app wants, and what was sent
//! that the device has not been heard to follow.
//!
//! | `wanted` | what it says | after a seek, with no play or stop due |
//! |---|---|---|
//! | `None` | nothing stands: the device has since done something of its own, or what was asked was dropped or taken out | the device goes on as it does |
//! | `Play` | it was last asked, or told, to play | it is to play |
//! | `Stop` | it was last asked to stop | it is to stop |
//!
//! `unanswered` has the starts and stops that the messages sent ask for and that have not been
//! heard, in the order sent. A message that asks for what the one before it asks for, or, with
//! none before it, for what the device is heard to do, adds none, as nothing is to be heard of it.
//! So they take turns. One is kept until [`ANSWER`] after its message.
//!
//! | the device is heard to start or stop | what that is | then |
//! |---|---|---|
//! | one of `unanswered` asks for it | the answer to the oldest that does: those before it were overtaken | it and those before it are dropped, and `wanted` stays |
//! | none does | the device's own doing | `unanswered` and `wanted` are forgotten |
//!
//! MIDI does not say which message a start or stop answers. So a press on the device's panel
//! that does what an unanswered message asks for is taken as its answer.

use tutti_sync::Ask;
use tutti_sync::arrayvec::ArrayVec;
use tutti_ump::Instant;
use tutti_universal_sysex::mtc::Rate;

use super::{ANSWER, DUE, UNANSWERED, sixteenth};

/// A message that has not been sent.
#[derive(Clone, Copy, Debug)]
pub(super) struct Due {
    pub(super) ask: Ask,
    /// Tells it from a later one of the same kind.
    pub(super) number: u64,
}

/// Whether the device is to play or to stop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Motion {
    Play,
    Stop,
}

impl Motion {
    /// What the device does, as it is heard to.
    fn heard(device: Device) -> Self {
        if device.plays { Self::Play } else { Self::Stop }
    }
}

/// A start or stop that was sent for and has not been heard.
#[derive(Clone, Copy, Debug)]
struct Unanswered {
    motion: Motion,
    /// From this instant on, it is no longer taken to come.
    until: Option<Instant>,
}

impl Unanswered {
    fn is_awaited(self, now: Instant) -> bool {
        self.until.is_none_or(|until| now < until)
    }
}

/// The device as the requests see it at one call.
#[derive(Clone, Copy, Debug)]
pub(super) struct Device {
    /// It follows MIDI Clock, and so takes a Song Position Pointer only while stopped.
    pub(super) clock: bool,
    /// It is heard to play.
    pub(super) plays: bool,
}

#[derive(Debug, Default)]
pub(super) struct Requests {
    /// What is to be sent, in the order it is sent.
    due: ArrayVec<Due, DUE>,
    count: u64,
    wanted: Option<Motion>,
    /// Oldest first. A full list drops its oldest.
    unanswered: ArrayVec<Unanswered, UNANSWERED>,
    /// The frame rate the device's time code last stated.
    pub(super) stated_rate: Option<Rate>,
    /// When a pointer that waits for the device to stop is given up.
    limit: Option<Instant>,
}

impl Requests {
    /// The messages that are due, in order, one that waits included.
    pub(super) fn due(&self) -> &[Due] {
        &self.due
    }

    /// The message that may be sent now: the first that is due, unless it is a pointer for a
    /// device that still plays.
    pub(super) fn sendable(&self, device: Device) -> Option<Due> {
        let first = self.due.first().copied()?;
        let waits = device.clock && device.plays && matches!(first.ask, Ask::Locate(_));
        (!waits).then_some(first)
    }

    /// When the pointer that waits now is given up.
    pub(super) fn limit(&self, device: Device) -> Option<Instant> {
        let waits = !self.due.is_empty() && self.sendable(device).is_none();
        self.limit.filter(|_| waits)
    }

    /// Takes note that the device was heard at `now` to have started or stopped.
    pub(super) fn hear(&mut self, device: Device, now: Instant) {
        let heard = Motion::heard(device);
        self.unanswered.retain(|sent| sent.is_awaited(now));
        match self.unanswered.iter().position(|sent| sent.motion == heard) {
            Some(index) => {
                self.unanswered.drain(..=index);
            }
            None => {
                self.unanswered.clear();
                self.wanted = None;
            }
        }
        if !device.plays {
            return;
        }
        // A pointer waits no longer for a device that has started again than for one that was
        // told to stop.
        if !self.due.is_empty() && self.sendable(device).is_none() {
            self.limit = now.checked_add(ANSWER);
        }
        // It plays, and no stop is on its way to it: it needs no play. One behind a stop or a
        // locate does.
        let goes_on = self
            .unanswered
            .last()
            .is_none_or(|sent| sent.motion == Motion::Play);
        if goes_on && self.due.first().is_some_and(|due| due.ask == Ask::Play) {
            self.due.remove(0);
        }
    }

    /// Makes what is due anew, after the app has asked `ask` of a device that is `driven`.
    /// Returns how many messages it cannot say.
    pub(super) fn ask(&mut self, ask: Ask, device: Device, driven: bool) -> u64 {
        match ask {
            Ask::Play => self.wanted = Some(Motion::Play),
            Ask::Stop => self.wanted = Some(Motion::Stop),
            Ask::Locate(_) => {}
        }
        if !driven {
            return 0;
        }
        let Device { clock, plays } = device;
        let mut unsayable = 0;
        let find = |wanted: fn(Ask) -> bool| self.due.iter().find(|due| wanted(due.ask)).copied();
        let pending_stop = find(|ask| ask == Ask::Stop);
        let pending_play = find(|ask| ask == Ask::Play);
        let mut locate = find(|ask| matches!(ask, Ask::Locate(_)));
        if let Ask::Locate(beat) = ask {
            if clock && sixteenth(beat).is_none() {
                unsayable = 1;
                locate = None;
            } else {
                locate = Some(self.due_for(ask));
            }
        }
        // What is still due says more than what the app asked before it.
        let wants_play = match ask {
            Ask::Play => true,
            Ask::Stop => false,
            Ask::Locate(_) if pending_play.is_some() => true,
            Ask::Locate(_) if pending_stop.is_some() => false,
            Ask::Locate(_) => self.wanted.map_or(plays, |wanted| wanted == Motion::Play),
        };
        // A pointer is heeded by a stopped device only.
        let pointer = clock && locate.is_some();
        let stops = match ask {
            Ask::Stop => true,
            Ask::Play => pointer && (plays || pending_stop.is_some()),
            Ask::Locate(_) if wants_play => pointer,
            Ask::Locate(_) => pending_stop.is_some() || pointer && plays,
        };
        let starts = wants_play
            && match ask {
                Ask::Locate(_) => locate.is_some() || pending_play.is_some(),
                _ => true,
            };
        let stop = stops.then(|| pending_stop.unwrap_or_else(|| self.due_for(Ask::Stop)));
        let play = starts.then(|| pending_play.unwrap_or_else(|| self.due_for(Ask::Play)));
        // One of each, so they fit.
        self.due = [stop, locate, play].into_iter().flatten().collect();
        unsayable
    }

    /// A message for `ask`, told apart from every earlier one.
    fn due_for(&mut self, ask: Ask) -> Due {
        self.count += 1;
        Due {
            ask,
            number: self.count,
        }
    }

    /// Takes out the message `number`, sent at `at`, if it is still due, and returns what it
    /// asked.
    pub(super) fn mark_sent(&mut self, number: u64, at: Instant, device: Device) -> Option<Ask> {
        let index = self.due.iter().position(|due| due.number == number)?;
        let ask = self.due.remove(index).ask;
        match ask {
            Ask::Stop => {
                self.expect(Motion::Stop, at, device);
                if device.clock {
                    self.limit = at.checked_add(ANSWER);
                }
            }
            // A device that follows time code is stopped by a locate.
            Ask::Locate(_) if !device.clock => self.expect(Motion::Stop, at, device),
            Ask::Locate(_) => {}
            Ask::Play => {
                self.expect(Motion::Play, at, device);
                // Until it is heard to, a device that was told to play is taken to play.
                self.wanted = Some(Motion::Play);
            }
        }
        Some(ask)
    }

    /// Takes note that a message sent at `at` asks the device for `motion`.
    fn expect(&mut self, motion: Motion, at: Instant, device: Device) {
        self.unanswered.retain(|sent| sent.is_awaited(at));
        let until = at.checked_add(ANSWER);
        let last = self.unanswered.last_mut();
        if motion
            == last
                .as_ref()
                .map_or(Motion::heard(device), |sent| sent.motion)
        {
            // Nothing more is to be heard. What is on its way may answer this message.
            if let Some(last) = last {
                last.until = until;
            }
            return;
        }
        if self.unanswered.is_full() {
            self.unanswered.remove(0);
        }
        self.unanswered.push(Unanswered { motion, until });
    }

    /// Takes out all that is due, as sent elsewhere.
    pub(super) fn take(&mut self) {
        self.due.clear();
        // What the app asked for is no more for this device.
        self.wanted = None;
    }

    /// Drops all that is due, and returns how many messages that was.
    pub(super) fn clear(&mut self) -> u64 {
        let dropped = self.due.len() as u64;
        self.due.clear();
        // What the app asked for did not reach the device.
        self.wanted = None;
        dropped
    }

    /// Forgets what is known of the device, as another one is followed. What is due has been
    /// cleared.
    pub(super) fn forget_device(&mut self) {
        self.unanswered.clear();
        self.stated_rate = None;
        self.limit = None;
    }
}
