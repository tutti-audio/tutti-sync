# tutti-sync-midi

Follow another device's MIDI Clock, MIDI Time Code or MIDI Machine Control, so that your Rust
program keeps time with a drum machine, a tape machine or a video player.

* MIDI Clock: the tempo, Start, Stop, Continue and the place in the song.
* MIDI Time Code: the time, the speed, and when the source stops or runs backwards.
* MIDI Machine Control: play, stop, locate and the other buttons of a controller. It can also
  build the commands you send back.

## Example

The crate is not on crates.io yet, so depend on it from git:

```toml
[dependencies]
tutti-sync-midi = { git = "https://github.com/tutti-audio/tutti-sync" }
```

A drum machine starts, and the follower hears of it:

```rust
use tutti_sync_midi::ClockReader;
use tutti_sync_midi::tutti_midi1::system::{Message, RealTime};
use tutti_sync_midi::MIDI_CLOCK_FOLLOW;
use tutti_sync_midi::tutti_sync::{Follower, Following};
use tutti_sync_midi::tutti_ump::Instant;

fn main() {
    let mut reader = ClockReader::new();
    let mut follower = Follower::new(MIDI_CLOCK_FOLLOW);

    // For each System message of the input, with the time it arrived.
    for (micros, message) in [(0, RealTime::Start), (1_000, RealTime::TimingClock)] {
        for event in reader.receive(Message::RealTime(message), Instant::from_micros(micros)) {
            follower.source(event);
        }
    }
    assert_eq!(follower.status().following, Following::Rolling);
    // Once a block, call `follower.step` and give the transport what it returns; and call
    // `reader.on_timeout` at `reader.deadline()`, giving the follower what it returns.
}
```

`PacketReader` does the same from the packets of an input, and follows one of its groups.
`DeviceFollower` goes on from there: it takes the packets, drives the transport, gives your tempo
and loop back at the end, and says what to send a device that is driven by Machine Control.
`cargo doc --open -p tutti-sync-midi` shows every type and a whole app side. The crate is
`no_std`. It opens no MIDI port: your program passes in each message.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in
this crate by you, as defined in the Apache-2.0 license, shall be dual licensed as above,
without any additional terms or conditions.
