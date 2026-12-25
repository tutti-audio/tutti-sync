# tutti-sync

[![CI](https://github.com/tutti-audio/tutti-sync/actions/workflows/ci.yml/badge.svg)](https://github.com/tutti-audio/tutti-sync/actions/workflows/ci.yml)
[![license](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)
[![rust 1.100+](https://img.shields.io/badge/rust-1.100%2B-orange.svg)](Cargo.toml)

Following another machine's tempo and position. It reads MIDI Clock or MIDI Time Code from
its arrival times and keeps a [tutti-timeline](https://github.com/tutti-audio/tutti-timeline)
transport with the source: its starts, stops, locates, tempo and speed. It also reads MIDI
Machine Control, and builds what an app sends to the machine it follows.

The crates are under [`crates/`](crates), each with its own README:

- [`tutti-sync`](crates/tutti-sync): the tick follower and the transport follower.
- [`tutti-sync-midi`](crates/tutti-sync-midi): the MIDI Clock, MIDI Time Code and MIDI Machine
  Control readers.

It builds for `thumbv7em-none-eabihf`, a target with no 64-bit atomics and no std. CI checks it.

## Example

An app following MIDI Clock or time code. It gives each System message of its input with the
time it arrived, and calls `block` before it renders each block. Nothing here reads a clock or
starts a thread.

```toml
[dependencies]
tutti-sync-midi = { git = "https://github.com/tutti-audio/tutti-sync" }
```

```rust
use tutti_sync_midi::tutti_midi1::system::{Common, Message, RealTime};
use tutti_sync_midi::tutti_sync::tutti_timeline::tutti_music::MeterMap;
use tutti_sync_midi::tutti_sync::tutti_timeline::tutti_tempo::TempoMap;
use tutti_sync_midi::tutti_sync::tutti_timeline::{Machine, Playback, Transport};
use tutti_sync_midi::tutti_sync::tutti_ump::Instant;
use tutti_sync_midi::tutti_sync::tutti_units::{Bpm, Frame, SampleRate, Samples};
use tutti_sync_midi::tutti_sync::{FollowSettings, Follower, Heard, SourceEvent};
use tutti_sync_midi::tutti_universal_sysex::mtc::Labels;
use tutti_sync_midi::{ClockReader, MtcReader};

/// Reads the source the user chose to follow.
enum Reader {
    Clock(ClockReader),
    TimeCode(MtcReader),
}

struct Following {
    reader: Reader,
    follower: Follower,
    /// The app's transport.
    machine: Machine,
}

impl Following {
    fn new(reader: Reader, transport: Transport) -> Self {
        let settings = match reader {
            Reader::Clock(_) => FollowSettings::MIDI_CLOCK,
            Reader::TimeCode(_) => FollowSettings::TIME_CODE,
        };
        Self {
            reader,
            follower: Follower::new(settings),
            machine: Machine::new(transport),
        }
    }

    /// Takes a System message of the input, which arrived at `at`.
    fn input(&mut self, message: Message, at: Instant) {
        let events = match (&mut self.reader, message) {
            (Reader::Clock(clock), message) => clock.read(message, at),
            (Reader::TimeCode(code), Message::Common(Common::QuarterFrame(piece))) => {
                code.quarter_frame(piece, at)
            }
            // A time code source also sends Full Messages, which are System Exclusive:
            // read one with `tutti_universal_sysex::read` and give it to `full_message`.
            (Reader::TimeCode(_), _) => return,
        };
        for event in events {
            self.follower.source(event);
        }
    }

    /// Takes a source that has gone silent for lost.
    fn on_timeout(&mut self, now: Instant) {
        let event: Option<SourceEvent> = match &mut self.reader {
            Reader::Clock(clock) => clock.on_timeout(now),
            Reader::TimeCode(code) => code.on_timeout(now),
        };
        if let Some(event) = event {
            self.follower.source(event);
        }
    }

    /// Before the block that starts at `next_block` is rendered. `heard` pairs a frame of the
    /// output with the time it is heard, on the input's clock; `latency` is the graph's.
    fn block(&mut self, now: Instant, heard: Heard, next_block: Frame, latency: Samples) {
        self.on_timeout(now);
        let commands = self
            .follower
            .step(self.machine.transport(), heard, next_block, latency);
        for command in commands {
            if self.machine.command(command, next_block + latency).is_err() {
                // The transport refused it, its queue being full: report it.
            }
        }
    }

    /// Takes the transport to `end`, which an audio engine does as it renders.
    fn render(&mut self, end: Frame) {
        while let Some(due) = self.machine.deadline().filter(|due| *due < end) {
            self.machine.advance(due);
        }
    }
}

// A source at 120 bpm, and an app at 90 with 10 ms blocks.
const BLOCK: u64 = 480;
let transport = Transport::new(
    TempoMap::constant(Bpm::new(90.0).unwrap()),
    MeterMap::default(),
    SampleRate::HZ_48000,
    Samples::new(BLOCK as usize),
);
let mut following = Following::new(Reader::Clock(ClockReader::new()), transport);
# // Time code is taken the same way.
# let midnight = Labels { hours: 0, minutes: 0, seconds: 0, frames: 0 };
# let _ = Reader::TimeCode(MtcReader::new(midnight));

following.input(Message::RealTime(RealTime::Start), Instant::from_micros(0));
let mut clock = 0;
for block in 0..300 {
    let now = Instant::from_micros(block * 10_000);
    // 24 Timing Clocks a quarter note: one each 20 833 µs at 120 bpm.
    while clock * 20_833 <= block * 10_000 {
        let at = Instant::from_micros(clock * 20_833);
        following.input(Message::RealTime(RealTime::TimingClock), at);
        clock += 1;
    }
    let next_block = Frame::new(block * BLOCK);
    let heard = Heard { frame: next_block, at: now };
    following.block(now, heard, next_block, Samples::new(BLOCK as usize));
    following.render(Frame::new((block + 1) * BLOCK));
}

assert!(matches!(following.machine.transport().playback(), Playback::Playing { .. }));
// The source's tempo, as read. The transport's own is this, trimmed while it closes on the
// source's position.
let tempo = following.follower.status().tempo.unwrap();
assert!((tempo.get() - 120.0).abs() < 0.1, "{tempo:?}");
```

## What belongs here

The follower's side of synchronisation, as sans-IO code: the loop that turns jittery arrivals
into a tempo and a position, the rules for lock and loss, and the commands that bring a
transport to the source. The messages themselves are
[tutti-midi-spec](https://github.com/tutti-audio/tutti-midi-spec)'s. Ableton Link is GPL and
would be a repository of its own.

## Minimum Rust version

Rust 1.100, the toolchain `rust-toolchain.toml` pins. Raising it is a minor release.

## Releasing

The sibling crates are git dependencies until they are published, and crates.io refuses a
crate with a git dependency, so those of tutti-units, tutti-midi-spec and tutti-timeline are
published first.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in
this crate by you, as defined in the Apache-2.0 license, shall be dual licensed as above,
without any additional terms or conditions.
