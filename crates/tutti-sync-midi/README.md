# tutti-sync-midi

Reads what MIDI says of where another machine is into the events
[tutti-sync](https://docs.rs/tutti-sync)'s follower takes, and MIDI Machine Control:

- `ClockReader`: MIDI Clock, with its Start, Stop, Continue and Song Position Pointer.
- `MtcReader`: MIDI Time Code's Quarter Frames and Full Message, and the NAK that says a
  source has stopped. It measures the speed, follows time code read from VITC and reports
  reverse.
- `MmcReader`: the Machine Control Commands a controller sends this device, as requests
  (play, stop, locate and so on) the app acts on; open loop only. `mmc_commands` builds what
  this device sends for what the follower asks. Its docs give the rule about echoes: what is
  received is never sent on.

The crate is sans-IO: no thread, clock or I/O. The caller gives it the arrival time of each
message. It is `no_std` and has no `unsafe` code.

## Example

```rust
use tutti_sync_midi::ClockReader;
use tutti_sync_midi::tutti_midi1::system::{Message, RealTime};
use tutti_sync_midi::tutti_sync::{FollowSettings, Follower};
use tutti_sync_midi::tutti_sync::tutti_ump::Instant;

let mut reader = ClockReader::new();
let mut follower = Follower::new(FollowSettings::MIDI_CLOCK);

// For each System message of the input, with the time it arrived.
for (micros, message) in [(0, RealTime::Start), (1_000, RealTime::TimingClock)] {
    for event in reader.read(Message::RealTime(message), Instant::from_micros(micros)) {
        follower.source(event);
    }
}
// Once a block, call `follower.step` and give the transport what it returns; and call
// `reader.on_timeout` at `reader.deadline()`, giving the follower what it returns.
```

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in
this crate by you, as defined in the Apache-2.0 license, shall be dual licensed as above,
without any additional terms or conditions.
