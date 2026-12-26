//! Follow another device's MIDI Clock, MIDI Time Code or MIDI Machine Control.
//!
//! With this crate your program can keep time with a drum machine, a sequencer, a tape machine or
//! a video player that sends MIDI. It reads their messages and says what the other device is
//! doing: started, stopped, where it is and how fast it goes.
//!
//! The three kinds of message differ in what they say:
//!
//! * **MIDI Clock** counts beats. It is 24 *ticks* (messages at an even pace) to a quarter note,
//!   so it carries the *tempo*, the speed in beats per minute. Drum machines send it.
//! * **MIDI Time Code** says a time, in hours, minutes, seconds and frames of video or film. It
//!   carries no tempo.
//! * **MIDI Machine Control** carries requests, such as play, stop and "go to this time", like
//!   the buttons of a tape machine.
//!
//! The readers give [`SourceEvent`](tutti_sync::SourceEvent)s, and a
//! [`tutti_sync::Follower`] turns those into commands for your *transport* (the part of your
//! program that plays, stops and counts beats). A reader is *locked* once the ticks arrive
//! steadily enough for its figures to be trusted.
//!
//! The crate reads no clock, starts no thread and opens no MIDI port. Every call takes the
//! [`Instant`](tutti_sync::tutti_ump::Instant) a message arrived.
//!
//! # Examples
//!
//! Reading the start of a drum machine:
//!
//! ```
//! use tutti_sync_midi::ClockReader;
//! use tutti_sync_midi::tutti_midi1::system::{Message, RealTime};
//! use tutti_sync_midi::tutti_sync::{FollowSettings, Follower};
//! use tutti_sync_midi::tutti_sync::tutti_ump::Instant;
//!
//! let mut reader = ClockReader::new();
//! let mut follower = Follower::new(FollowSettings::MIDI_CLOCK);
//!
//! // For each System message of the input, with the time it arrived.
//! for (micros, message) in [(0, RealTime::Start), (1_000, RealTime::TimingClock)] {
//!     for event in reader.read(Message::RealTime(message), Instant::from_micros(micros)) {
//!         follower.source(event);
//!     }
//! }
//! // Once a block, call `follower.step` and give the transport what it returns; and call
//! // `reader.on_timeout` at `reader.deadline()`, giving the follower what it returns.
//! ```
//!
//! # Following a source in an app
//!
//! A whole app side, for MIDI Clock or time code. It passes each message on as it arrives, and
//! calls `block` before it renders each block of audio:
//!
//! ```
//! use tutti_sync_midi::tutti_midi1::system::{Common, Message, RealTime};
//! use tutti_sync_midi::tutti_sync::tutti_timeline::tutti_music::MeterMap;
//! use tutti_sync_midi::tutti_sync::tutti_timeline::tutti_tempo::TempoMap;
//! use tutti_sync_midi::tutti_sync::tutti_timeline::{Machine, Playback, Transport};
//! use tutti_sync_midi::tutti_sync::tutti_ump::Instant;
//! use tutti_sync_midi::tutti_sync::tutti_units::{Bpm, Frame, SampleRate, Samples};
//! use tutti_sync_midi::tutti_sync::{FollowSettings, Follower, Heard, SourceEvent};
//! use tutti_sync_midi::tutti_universal_sysex::mtc::Labels;
//! use tutti_sync_midi::{ClockReader, MtcReader};
//!
//! /// Reads the source the user chose to follow.
//! enum Reader {
//!     Clock(ClockReader),
//!     TimeCode(MtcReader),
//! }
//!
//! struct Following {
//!     reader: Reader,
//!     follower: Follower,
//!     /// The app's transport.
//!     machine: Machine,
//! }
//!
//! impl Following {
//!     fn new(reader: Reader, transport: Transport) -> Self {
//!         let settings = match reader {
//!             Reader::Clock(_) => FollowSettings::MIDI_CLOCK,
//!             Reader::TimeCode(_) => FollowSettings::TIME_CODE,
//!         };
//!         Self {
//!             reader,
//!             follower: Follower::new(settings),
//!             machine: Machine::new(transport),
//!         }
//!     }
//!
//!     /// Takes a System message of the input, which arrived at `at`.
//!     fn input(&mut self, message: Message, at: Instant) {
//!         let events = match (&mut self.reader, message) {
//!             (Reader::Clock(clock), message) => clock.read(message, at),
//!             (Reader::TimeCode(code), Message::Common(Common::QuarterFrame(piece))) => {
//!                 code.quarter_frame(piece, at)
//!             }
//!             // A time code source also sends Full Messages, which are System Exclusive:
//!             // read one with `tutti_universal_sysex::read` and give it to `full_message`.
//!             (Reader::TimeCode(_), _) => return,
//!         };
//!         for event in events {
//!             self.follower.source(event);
//!         }
//!     }
//!
//!     /// Takes a source that has gone silent for lost.
//!     fn on_timeout(&mut self, now: Instant) {
//!         let event: Option<SourceEvent> = match &mut self.reader {
//!             Reader::Clock(clock) => clock.on_timeout(now),
//!             Reader::TimeCode(code) => code.on_timeout(now),
//!         };
//!         if let Some(event) = event {
//!             self.follower.source(event);
//!         }
//!     }
//!
//!     /// Before the block that starts at `next_block` is rendered. `heard` pairs a frame of the
//!     /// output with the time it is heard, on the input's clock; `latency` is the graph's.
//!     fn block(&mut self, now: Instant, heard: Heard, next_block: Frame, latency: Samples) {
//!         self.on_timeout(now);
//!         let commands = self
//!             .follower
//!             .step(self.machine.transport(), heard, next_block, latency);
//!         for command in commands {
//!             if self.machine.command(command, next_block + latency).is_err() {
//!                 // The transport refused it, its queue being full: report it.
//!             }
//!         }
//!     }
//!
//!     /// Takes the transport to `end`, which an audio engine does as it renders.
//!     fn render(&mut self, end: Frame) {
//!         while let Some(due) = self.machine.deadline().filter(|due| *due < end) {
//!             self.machine.advance(due);
//!         }
//!     }
//! }
//!
//! // A source at 120 bpm, and an app at 90 with 10 ms blocks.
//! const BLOCK: u64 = 480;
//! let transport = Transport::new(
//!     TempoMap::constant(Bpm::new(90.0).unwrap()),
//!     MeterMap::default(),
//!     SampleRate::HZ_48000,
//!     Samples::new(BLOCK as usize),
//! );
//! let mut following = Following::new(Reader::Clock(ClockReader::new()), transport);
//! # // Time code is taken the same way.
//! # let midnight = Labels { hours: 0, minutes: 0, seconds: 0, frames: 0 };
//! # let _ = Reader::TimeCode(MtcReader::new(midnight));
//!
//! following.input(Message::RealTime(RealTime::Start), Instant::from_micros(0));
//! let mut clock = 0;
//! for block in 0..300 {
//!     let now = Instant::from_micros(block * 10_000);
//!     // 24 Timing Clocks a quarter note: one each 20 833 µs at 120 bpm.
//!     while clock * 20_833 <= block * 10_000 {
//!         let at = Instant::from_micros(clock * 20_833);
//!         following.input(Message::RealTime(RealTime::TimingClock), at);
//!         clock += 1;
//!     }
//!     let next_block = Frame::new(block * BLOCK);
//!     let heard = Heard { frame: next_block, at: now };
//!     following.block(now, heard, next_block, Samples::new(BLOCK as usize));
//!     following.render(Frame::new((block + 1) * BLOCK));
//! }
//!
//! assert!(matches!(following.machine.transport().playback(), Playback::Playing { .. }));
//! // The source's tempo, as read. The transport's own is this, trimmed while it closes on the
//! // source's position.
//! let tempo = following.follower.status().tempo.unwrap();
//! assert!((tempo.get() - 120.0).abs() < 0.1, "{tempo:?}");
//! ```
//!
//! # Which type do you need?
//!
//! **For MIDI Clock**, use a [`ClockReader`].
//!
//! **For MIDI Time Code**, use an [`MtcReader`].
//!
//! **For the buttons of a controller** that uses MIDI Machine Control, use an [`MmcReader`]. To
//! send such commands to the device you follow, use [`mmc_commands`].
//!
//! # Platform support
//!
//! The crate is `no_std`, has no `unsafe` code and needs no operating system.
//!
//! [`tutti_sync`], [`tutti_midi1`] and [`tutti_universal_sysex`] are re-exported: their types are
//! the events this crate gives and the messages it takes.
#![forbid(unsafe_code)]
#![no_std]
#![deny(missing_docs)]
#![cfg_attr(docsrs, feature(doc_cfg))]

mod clock;
mod mmc;
mod mtc;
mod origin;

pub use tutti_midi1;
pub use tutti_sync;
pub use tutti_universal_sysex;

pub use clock::{ClockCounts, ClockEvents, ClockReader};
pub use mmc::{MmcReader, MmcRequest, MmcRequests, mmc_commands};
pub use mtc::{MtcCounts, MtcEvents, MtcReader};

#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct ReadmeDoctests;

// The repository's README, which no published crate carries: a doctest of this workspace only.
#[cfg(doctest)]
#[doc = include_str!("../../../README.md")]
struct RepositoryReadmeDoctests;
