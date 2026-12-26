# tutti-sync

Follows another machine's tempo and position:

- [`Ticks`] follows a periodic tick, such as MIDI Timing Clock, from its arrival times: the
  period, the position between two ticks, lock and loss.
- [`Follower`] takes what a reader says of a source and returns the commands that keep a
  [tutti-timeline](https://github.com/tutti-audio/tutti-timeline) transport with it: start,
  stop, locate, tempo and a correction of the position. A source states beats, and sets the
  tempo, or states a time, which the app's own tempo map places.

The crate is sans-IO: no thread, clock or I/O. The caller gives it the arrival time of each
message. It is `no_std` and has no `unsafe` code.

## Example

MIDI Clock sends 24 Timing Clocks to a quarter note. [`Ticks`] turns their arrivals, jitter
and all, into a count, a filtered period and a position between two clocks.

```rust
use tutti_sync::{TickSettings, TickState, Ticks};
use tutti_sync::tutti_ump::Instant;

// 125 bpm, a clock every 20 ms, every other one a millisecond late.
let mut clock = Ticks::new(TickSettings::MIDI_CLOCK);
for n in 0..96 {
    clock.tick(Instant::from_micros(n * 20_000 + 1_000 * (n % 2)));
}
assert_eq!(clock.state(), TickState::Locked);
let bpm = 60.0 / (24.0 * clock.period().unwrap().get());
assert!((bpm - 125.0).abs() < 0.1);
```

[`Ticks`]: https://docs.rs/tutti-sync/latest/tutti_sync/struct.Ticks.html
[`Follower`]: https://docs.rs/tutti-sync/latest/tutti_sync/struct.Follower.html

The `serde` feature, which enables no `std`, adds `Serialize` and `Deserialize` to `FollowSettings` and `Freewheel`, the
settings an app saves.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in
this crate by you, as defined in the Apache-2.0 license, shall be dual licensed as above,
without any additional terms or conditions.
