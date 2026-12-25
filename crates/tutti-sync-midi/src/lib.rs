//! Reads the MIDI messages that say where another machine is into the
//! [`SourceEvent`](tutti_sync::SourceEvent)s a [`tutti_sync::Follower`] follows.
//!
//! [`ClockReader`] reads MIDI Clock: Timing Clock, 24 to a quarter note, with Start, Stop,
//! Continue and Song Position Pointer.
//!
//! The crate is sans-IO: it reads no clock and starts no thread. Every call takes the
//! [`Instant`](tutti_sync::tutti_ump::Instant) a message arrived. The crate is `no_std` and
//! has no `unsafe` code.
//!
//! [`tutti_sync`] and [`tutti_midi1`] are re-exported: their types are the events this crate
//! gives and the messages it takes.
#![forbid(unsafe_code)]
#![no_std]
#![deny(missing_docs)]
#![cfg_attr(docsrs, feature(doc_cfg))]

mod clock;

pub use tutti_midi1;
pub use tutti_sync;

pub use clock::{ClockCounts, ClockEvents, ClockReader};

#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct ReadmeDoctests;
