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
//! [`Instant`](tutti_ump::Instant) a message arrived.
//!
//! # Examples
//!
//! Reading the start of a drum machine:
//!
//! ```
//! use tutti_sync_midi::ClockReader;
//! use tutti_sync_midi::tutti_midi1::system::{Message, RealTime};
//! use tutti_sync_midi::MIDI_CLOCK_FOLLOW;
//! use tutti_sync_midi::tutti_sync::Follower;
//! use tutti_sync_midi::tutti_ump::Instant;
//!
//! let mut reader = ClockReader::new();
//! let mut follower = Follower::new(MIDI_CLOCK_FOLLOW);
//!
//! // For each System message of the input, with the time it arrived.
//! for (micros, message) in [(0, RealTime::Start), (1_000, RealTime::TimingClock)] {
//!     for event in reader.receive(Message::RealTime(message), Instant::from_micros(micros)) {
//!         follower.source(event);
//!     }
//! }
//! // Once a block, call `follower.step` and give the transport what it returns; and call
//! // `reader.on_timeout` at `reader.deadline()`, giving the follower what it returns.
//! ```
//!
//! # Following a source in an app
//!
//! A whole app side, for MIDI Clock or time code. It passes each packet on as it arrives, and
//! calls `block` before it renders each block of audio:
//!
//! ```
//! use tutti_sync_midi::{MIDI_CLOCK_FOLLOW, PacketReader};
//! use tutti_sync_midi::tutti_midi1::system::{Message as System, RealTime};
//! use tutti_sync_midi::tutti_sync::tutti_timeline::tutti_music::MeterMap;
//! use tutti_sync_midi::tutti_sync::tutti_timeline::tutti_tempo::TempoMap;
//! use tutti_sync_midi::tutti_sync::tutti_timeline::{CommandId, Machine, Playback, Transport};
//! use tutti_sync_midi::tutti_ump::{Group, Instant, Message, Ump};
//! use tutti_sync_midi::tutti_sync::tutti_units::{Bpm, Frame, SampleRate, Samples};
//! use tutti_sync_midi::tutti_sync::{FollowSettings, Follower, Heard};
//!
//! struct Following {
//!     reader: PacketReader,
//!     follower: Follower,
//!     /// The app's transport.
//!     machine: Machine,
//!     /// The numbers of the follower's commands.
//!     given: Vec<CommandId>,
//! }
//!
//! impl Following {
//!     /// `reader` is `PacketReader::midi_clock()` or `PacketReader::time_code(start)`,
//!     /// with the settings that go with it.
//!     fn new(reader: PacketReader, settings: FollowSettings, transport: Transport) -> Self {
//!         Self {
//!             reader,
//!             follower: Follower::new(settings),
//!             machine: Machine::new(transport),
//!             given: Vec::new(),
//!         }
//!     }
//!
//!     /// Takes a packet of the input, which arrived at `at`.
//!     fn input(&mut self, packet: Ump, at: Instant) {
//!         for event in self.reader.receive(packet, at) {
//!             self.follower.source(event);
//!         }
//!     }
//!
//!     /// Before the block that starts at `next_block` is rendered. `heard` pairs a frame of the
//!     /// output with the time it is heard, on the input's clock; `latency` is the graph's.
//!     fn block(&mut self, now: Instant, heard: Heard, next_block: Frame, latency: Samples) {
//!         // A source that has gone silent is lost.
//!         if let Some(event) = self.reader.on_timeout(now) {
//!             self.follower.source(event);
//!         }
//!         // The frame on which the last of the follower's commands that still wait takes
//!         // effect.
//!         self.given.retain(|&id| self.machine.is_waiting(id));
//!         let ids = self.given.iter();
//!         let waiting = ids.filter_map(|&id| self.machine.command_frame(id)).max();
//!         let commands = self
//!             .follower
//!             .step(self.machine.transport(), heard, next_block, latency, waiting);
//!         for command in commands {
//!             match self.machine.command(command, next_block + latency) {
//!                 Ok(queued) => self.given.push(queued.id),
//!                 // The transport refused it, its queue being full: report it.
//!                 Err(_) => {}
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
//! let reader = PacketReader::midi_clock();
//! let mut following = Following::new(reader, MIDI_CLOCK_FOLLOW, transport);
//!
//! let packet = |message| Ump::from(Message::System(Group::MIN, System::RealTime(message)));
//! following.input(packet(RealTime::Start), Instant::from_micros(0));
//! let mut clock = 0;
//! for block in 0..300 {
//!     let now = Instant::from_micros(block * 10_000);
//!     // 24 Timing Clocks a quarter note: one each 20 833 µs at 120 bpm.
//!     while clock * 20_833 <= block * 10_000 {
//!         let at = Instant::from_micros(clock * 20_833);
//!         following.input(packet(RealTime::TimingClock), at);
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
//! **To have a transport follow a device**, use a [`DeviceFollower`]. It takes the port's packets,
//! drives your [`Machine`](tutti_sync::tutti_timeline::Machine), gives your tempo and loop back at
//! the end, and says what to send a device that is to be driven by Machine Control.
//!
//! **To read what a port sends**, as packets, without a transport, use a [`PacketReader`]. It reads
//! MIDI Clock or time code, and keeps to one group.
//!
//! **For MIDI Clock you have taken out of its packets**, use a [`ClockReader`].
//!
//! **For MIDI Time Code you have taken out of its packets**, use an [`MtcReader`].
//!
//! **For the buttons of a controller** that uses MIDI Machine Control, use an [`MmcReader`].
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

extern crate alloc;

mod clock;
mod config;
mod device;
mod mmc;
mod mtc;
mod packet;
mod presets;

pub use tutti_midi1;
pub use tutti_sync;
pub use tutti_ump;
pub use tutti_universal_sysex;

pub use clock::{ClockCounts, ClockEvents, ClockReader};
pub use config::{FollowConfig, FollowSource, MachineControl};
pub use device::{CommandRoute, DeviceFollower, FollowerLosses, Outgoing, Polled, RenderPosition};
pub use mmc::{MmcReader, MmcRequest, MmcRequests};
pub use mtc::{MtcEvents, MtcReader};
pub use packet::{PacketEvents, PacketReader};
pub use presets::{MIDI_CLOCK_FOLLOW, MIDI_CLOCK_TICKS, TIME_CODE_FOLLOW};

#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct ReadmeDoctests;

// The repository's README, which no published crate carries: a doctest of this workspace only.
#[cfg(doctest)]
#[doc = include_str!("../../../README.md")]
struct RepositoryReadmeDoctests;
