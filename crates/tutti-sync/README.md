# tutti-sync

Keep your Rust program in time with another device, such as a drum machine.

* Start, stop and move your transport (the part that plays and counts beats) when the other
  device does.
* Play at its tempo, correcting small differences so that the two do not drift apart.
* Turn the uneven arrival times of a repeated message into a steady tempo.

For MIDI, add [`tutti-sync-midi`](https://github.com/tutti-audio/tutti-sync/tree/main/crates/tutti-sync-midi),
which reads the messages for this crate.

## Example

The crate is not on crates.io yet, so depend on it from git:

```toml
[dependencies]
tutti-sync = { git = "https://github.com/tutti-audio/tutti-sync" }
```

MIDI Clock sends 24 ticks to a quarter note. This finds the tempo from their arrival times, though
every other one is late:

```rust
use core::num::NonZeroU32;
use tutti_sync::{TickSettings, TickState, Ticks};
use tutti_sync::tutti_units::Seconds;
use tutti_sync::tutti_midi1::Instant;

fn main() {
    // 125 bpm is a tick every 20 ms. Here every other one is a millisecond late.
    let settings = TickSettings::new(
        NonZeroU32::new(24).unwrap(),
        Seconds::new(0.002),
        Seconds::new(0.2),
        Seconds::new(0.1),
    )
    .unwrap();
    let mut clock = Ticks::new(settings);
    for n in 0..96 {
        clock.tick(Instant::from_micros(n * 20_000 + 1_000 * (n % 2)));
    }
    assert_eq!(clock.state(), TickState::Locked);
    let bpm = clock.period().map(|period| 60.0 / (24.0 * period.get()));
    assert!(bpm.is_some_and(|bpm| (bpm - 125.0).abs() < 0.1));
}
```

`cargo doc --open -p tutti-sync` shows every type, with an example of keeping a transport with a
source. The crate is `no_std`. The `serde` feature saves the follower's settings and the app's
tempo map and loop.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in
this crate by you, as defined in the Apache-2.0 license, shall be dual licensed as above,
without any additional terms or conditions.
