//! Follows another machine's tempo and position.
//!
//! [`Ticks`] follows a periodic tick from its arrival times, MIDI Timing Clock being one: it
//! filters them through a delay-locked loop into a period and a position, counts them, says
//! when it is locked, rides out a missed or late one and says when the source is lost.
//!
//! A [`Follower`] takes what a reader says of a source ([`SourceEvent`]) and returns the
//! commands that keep a [`tutti_timeline`] transport with it.
//!
//! The crate is sans-IO: it reads no clock and starts no thread. Every call takes the time it
//! is given, as an [`Instant`](tutti_ump::Instant) of the input the messages arrive on. The
//! crate is `no_std` and has no `unsafe` code.
//!
//! [`tutti_units`], [`tutti_ump`], [`tutti_timeline`] and [`arrayvec`] are re-exported: their
//! types are the figures, the times, the commands and the lists of them that this crate's
//! signatures name.
#![forbid(unsafe_code)]
#![cfg_attr(not(test), no_std)]
#![deny(missing_docs)]
#![cfg_attr(docsrs, feature(doc_cfg))]

mod dll;
mod event;
mod follower;
mod ticks;
mod trim;

pub use arrayvec;
pub use tutti_timeline;
pub use tutti_ump;
pub use tutti_units;

pub use event::{Position, Reading, SourceEvent};
pub use follower::{
    Ask, Commands, FollowSettings, Follower, Following, Freewheel, Heard, Intent, Reply, Status,
};

pub use ticks::{TickCounts, TickSettings, TickState, Ticks};

#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct ReadmeDoctests;
