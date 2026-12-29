//! Keep your program in time with another device, such as a drum machine.
//!
//! A drum machine and a computer started side by side drift apart, because their clocks are never
//! exactly alike. So one of them leads and sends messages about its time, and the other follows.
//! This crate is the following side: it turns those messages into "start", "stop", "go here" and
//! "play this fast" for your program.
//!
//! Four words come up everywhere:
//!
//! * A *tick* is a message that is sent again and again at an even pace, such as the MIDI Timing
//!   Clock. Its arrivals are never quite even.
//! * The *tempo* is how fast the music goes, in beats per minute (bpm).
//! * A follower is *locked* once enough ticks have arrived close to when it expected them, so
//!   that its tempo can be trusted.
//! * The *transport* is the part of a program that plays, stops and counts beats. Here it is a
//!   [`tutti_timeline`] [`Transport`](tutti_timeline::Transport).
//!
//! The crate reads no clock, starts no thread and opens no device. Your program reads the
//! messages and passes each one in with the time it arrived, as an
//! [`Instant`](tutti_midi1::Instant).
//!
//! # Examples
//!
//! MIDI Clock sends 24 ticks to a quarter note. [`Ticks`] turns their arrivals, uneven as they
//! are, into a count, a steady period (the time from one tick to the next) and a place between
//! two ticks:
//!
//! ```
//! use core::num::NonZeroU32;
//! use tutti_sync::{TickSettings, TickState, Ticks};
//! use tutti_sync::tutti_units::Seconds;
//! use tutti_sync::tutti_midi1::Instant;
//!
//! // 125 bpm is a tick every 20 ms. Here every other one is a millisecond late.
//! let settings = TickSettings::new(
//!     NonZeroU32::new(24).unwrap(),
//!     Seconds::new(0.002),
//!     Seconds::new(0.2),
//!     Seconds::new(0.1),
//! )
//! .unwrap();
//! let mut clock = Ticks::new(settings);
//! for n in 0..96 {
//!     clock.tick(Instant::from_micros(n * 20_000 + 1_000 * (n % 2)));
//! }
//! assert_eq!(clock.state(), TickState::Locked);
//! let bpm = 60.0 / (24.0 * clock.period().unwrap().get());
//! assert!((bpm - 125.0).abs() < 0.1);
//! ```
//!
//! # Which type do you need?
//!
//! **To keep a transport with another device**, use a [`Follower`]. You give it the
//! [`SourceEvent`]s of the device (the *source*), and once a block it returns the commands for the
//! transport. [`Follower`] has a complete example.
//!
//! **To get those events from MIDI**, use the readers of the `tutti-sync-midi` crate. A reader of
//! another protocol makes [`SourceEvent`]s itself.
//!
//! **To follow only a tick**, for a tempo display for example, use [`Ticks`].
//!
//! # Platform support
//!
//! The crate is `no_std`, has no `unsafe` code and needs no operating system.
//!
//! [`tutti_units`], [`tutti_midi1`], [`tutti_timeline`] and [`arrayvec`] are re-exported: this
//! crate's signatures use their units, times, commands and lists.
//!
//! # Crate features
//!
//! * `serde` (off by default): `Serialize` and `Deserialize` of [`FollowSettings`],
//!   [`Freewheel`] and [`AppTransport`], what an app saves. It turns on the `serde` feature of
//!   [`tutti_timeline`] and enables no `std`.
#![forbid(unsafe_code)]
#![cfg_attr(not(test), no_std)]
#![deny(missing_docs)]
#![cfg_attr(docsrs, feature(doc_cfg))]

extern crate alloc;

mod dll;
mod event;
mod follower;
mod history;
mod source;
mod state;
mod ticks;
mod trim;

pub use arrayvec;
pub use tutti_midi1;
pub use tutti_timeline;
pub use tutti_units;

pub use event::{Position, Reading, SourceEvent};
pub use follower::{
    AppTransport, Ask, Commands, FollowSettings, Follower, Following, Freewheel, Heard, Intent,
    Reply, Status,
};

pub use ticks::{TickCounts, TickSettings, TickState, Ticks};

#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct ReadmeDoctests;
