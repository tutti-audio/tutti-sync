# tutti-sync

[![CI](https://github.com/tutti-audio/tutti-sync/actions/workflows/ci.yml/badge.svg)](https://github.com/tutti-audio/tutti-sync/actions/workflows/ci.yml)
[![license](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)
[![rust 1.100+](https://img.shields.io/badge/rust-1.100%2B-orange.svg)](Cargo.toml)

Following another machine's tempo and position. So far it follows a periodic tick, MIDI Timing
Clock being one, from its arrival times (the period, the position between two ticks, lock and
loss), and keeps a [tutti-timeline](https://github.com/tutti-audio/tutti-timeline) transport
with a source's starts, stops, locates and readings.

The crates are under [`crates/`](crates), each with its own README:

- [`tutti-sync`](crates/tutti-sync): the tick follower and the transport follower.
- [`tutti-sync-midi`](crates/tutti-sync-midi): reads MIDI Clock with its Start, Stop, Continue
  and Song Position Pointer, and MIDI Time Code.

It builds for `thumbv7em-none-eabihf`, a target with no 64-bit atomics and no std. CI checks it.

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
