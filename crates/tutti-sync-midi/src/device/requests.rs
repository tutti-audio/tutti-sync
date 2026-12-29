//! What is asked of the device: the messages that are due, and what is known of the device by
//! them.
//!
//! Two facts say what the device was asked, each with its own values:
//!
//! | `asked` | what it says | after a seek, with no play or stop due |
//! |---|---|---|
//! | `None` | nothing stands: the device has since done something of its own, or what was asked was dropped or taken out | the device goes on as it does |
//! | `Play` | it was last asked, or told, to play | it is to play |
//! | `Stop` | it was last asked to stop | it is to stop |
//!
//! | `has_sent_stop` | when the device is then heard to stop |
//! |---|---|
//! | `false` | it did so of its own: `asked` is forgotten |
//! | `true` | it did so as told: `asked` stays |
//!
//! `has_sent_stop` is so from a message that stops the device until it is heard to play.

use tutti_sync::Ask;
use tutti_sync::arrayvec::ArrayVec;
use tutti_ump::Instant;
use tutti_universal_sysex::mtc::Rate;

use super::{ANSWER, DUE, sixteenth};

/// A message that has not been sent.
#[derive(Clone, Copy, Debug)]
pub(super) struct Due {
    pub(super) ask: Ask,
    /// Tells it from a later one of the same kind.
    pub(super) number: u64,
}

/// What the app last asked the device to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Motion {
    Play,
    Stop,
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
    asked: Option<Motion>,
    has_sent_stop: bool,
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

    /// Takes note of what the device did of its own, by `now`: it has started or stopped.
    pub(super) fn hear(&mut self, device: Device, now: Instant) {
        if !device.plays {
            if !self.has_sent_stop {
                self.asked = None;
            }
            return;
        }
        self.has_sent_stop = false;
        self.asked = None;
        // A pointer waits no longer for a device that has started again than for one that was
        // told to stop.
        if !self.due.is_empty() && self.sendable(device).is_none() {
            self.limit = now.checked_add(ANSWER);
        }
        // It has started by itself: it needs no play. One behind a stop or a locate does.
        if self.due.first().is_some_and(|due| due.ask == Ask::Play) {
            self.due.remove(0);
        }
    }

    /// Makes what is due anew, after the app has asked `ask` of a device that is `driven`.
    /// Returns how many messages it cannot say.
    pub(super) fn ask(&mut self, ask: Ask, device: Device, driven: bool) -> u64 {
        match ask {
            Ask::Play => self.asked = Some(Motion::Play),
            Ask::Stop => self.asked = Some(Motion::Stop),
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
            Ask::Locate(_) => self.asked.map_or(plays, |asked| asked == Motion::Play),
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
    pub(super) fn mark_sent(&mut self, number: u64, at: Instant, clock: bool) -> Option<Ask> {
        let index = self.due.iter().position(|due| due.number == number)?;
        let ask = self.due.remove(index).ask;
        match ask {
            Ask::Stop => {
                self.has_sent_stop = true;
                if clock {
                    self.limit = at.checked_add(ANSWER);
                }
            }
            // A device that follows time code is stopped by a locate.
            Ask::Locate(_) => self.has_sent_stop |= !clock,
            // Until it is heard to, a device that was told to play is taken to play.
            Ask::Play => self.asked = Some(Motion::Play),
        }
        Some(ask)
    }

    /// Takes out all that is due, as sent elsewhere.
    pub(super) fn take(&mut self) {
        self.due.clear();
        // What the app asked for is no more for this device.
        self.asked = None;
    }

    /// Drops all that is due, and returns how many messages that was.
    pub(super) fn clear(&mut self) -> u64 {
        let dropped = self.due.len() as u64;
        self.due.clear();
        // What the app asked for did not reach the device.
        self.asked = None;
        dropped
    }

    /// Forgets what is known of the device, as another one is followed. What is due has been
    /// cleared.
    pub(super) fn forget_device(&mut self) {
        self.has_sent_stop = false;
        self.stated_rate = None;
        self.limit = None;
    }
}
