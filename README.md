# tutti-sync

[![CI](https://github.com/tutti-audio/tutti-sync/actions/workflows/ci.yml/badge.svg)](https://github.com/tutti-audio/tutti-sync/actions/workflows/ci.yml)
[![license](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)
[![rust 1.100+](https://img.shields.io/badge/rust-1.100%2B-orange.svg)](Cargo.toml)

tutti-sync lets your Rust program keep time with another device, so that a drum machine and a
computer play together. The other device leads and your program follows it.

* Start, stop and jump when the other device does.
* Play at its tempo (speed), and stay in step while it changes.
* Follow MIDI Clock, MIDI Time Code or MIDI Machine Control.
* Carry on through a short silence, such as a loose cable.

## Example

The crates are not on crates.io yet, so depend on this one from git. It brings the others with
it.

```toml
[dependencies]
tutti-sync-midi = { git = "https://github.com/tutti-audio/tutti-sync" }
```

Here a drum machine plays at 120 beats per minute, and a program set to 90 follows it:

```rust
use tutti_sync_midi::ClockReader;
use tutti_sync_midi::tutti_midi1::system::{Message, RealTime};
use tutti_sync_midi::tutti_sync::tutti_timeline::tutti_music::MeterMap;
use tutti_sync_midi::tutti_sync::tutti_timeline::tutti_tempo::TempoMap;
use tutti_sync_midi::tutti_sync::tutti_timeline::{Machine, Transport};
use tutti_sync_midi::tutti_ump::Instant;
use tutti_sync_midi::tutti_sync::tutti_units::{Bpm, Frame, SampleRate, Samples};
use tutti_sync_midi::MIDI_CLOCK_FOLLOW;
use tutti_sync_midi::tutti_sync::{Follower, Following, Heard};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // The program's transport: 90 bpm, 48 kHz, in blocks of 480 frames (10 ms).
    let map = TempoMap::constant(Bpm::new(90.0).ok_or("no tempo")?);
    let block_len = Samples::new(480);
    let transport = Transport::new(map, MeterMap::default(), SampleRate::HZ_48000, block_len);
    let mut machine = Machine::new(transport);

    let mut reader = ClockReader::new();
    let mut follower = Follower::new(MIDI_CLOCK_FOLLOW);

    // The drum machine says Start, then sends 24 clocks a quarter note: one each 20 833 µs.
    let start = Message::RealTime(RealTime::Start);
    reader.receive(start, Instant::from_micros(0)).into_iter().for_each(|e| follower.source(e));
    let mut clocks = 0;
    // The numbers of the follower's commands.
    let mut given = Vec::new();

    for block in 0..300 {
        let now = Instant::from_micros(block * 10_000);
        while clocks * 20_833 <= block * 10_000 {
            let at = Instant::from_micros(clocks * 20_833);
            let clock = Message::RealTime(RealTime::TimingClock);
            reader.receive(clock, at).into_iter().for_each(|e| follower.source(e));
            clocks += 1;
        }

        // Once a block: ask what the transport should do, and do it.
        let frame = Frame::new(block * 480);
        let heard = Heard { frame, at: now };
        // The frame on which the last of the follower's commands that still wait takes effect.
        given.retain(|&id| machine.is_waiting(id));
        let waiting = given.iter().filter_map(|&id| machine.command_frame(id)).max();
        for command in follower.step(machine.transport(), heard, frame, Samples::ZERO, waiting) {
            given.push(machine.command(command, frame)?.id);
        }
        // An audio engine does this as it renders.
        let end = Frame::new((block + 1) * 480);
        while let Some(due) = machine.deadline().filter(|&due| due < end) {
            machine.advance(due);
        }
    }

    assert_eq!(follower.status().following, Following::Rolling);
    let tempo = follower.status().tempo.ok_or("no tempo yet")?;
    assert!((tempo.get() - 120.0).abs() < 0.1);
    Ok(())
}
```

## The crates

| Looking for | Use |
|---|---|
| Following MIDI Clock, MIDI Time Code or MIDI Machine Control | [`tutti-sync-midi`](crates/tutti-sync-midi) |
| Keeping a transport with a source of another kind, or smoothing the arrivals of a tick | [`tutti-sync`](crates/tutti-sync) |

## Good to know

The transport comes from [tutti-timeline](https://github.com/tutti-audio/tutti-timeline). The
crates read no clock, start no thread and open no MIDI port: your program passes in each message
with the time it arrived. They are `no_std`, and also build for targets with no 64-bit atomics.

Rust 1.100 or later. To work on this repository, see [CONTRIBUTING.md](CONTRIBUTING.md).

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in
these crates by you, as defined in the Apache-2.0 license, shall be dual licensed as above,
without any additional terms or conditions.
