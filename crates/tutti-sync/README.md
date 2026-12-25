# tutti-sync

Follows another machine's tempo and position (MIDI Clock, MIDI Time Code, MIDI Machine
Control).

The crate is sans-IO: no thread, clock or I/O. The caller gives it the arrival time of each
message. It is `no_std` and has no `unsafe` code.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in
this crate by you, as defined in the Apache-2.0 license, shall be dual licensed as above,
without any additional terms or conditions.
