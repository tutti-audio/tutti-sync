# Contributing to tutti-sync

## What belongs here

The follower's side of synchronisation, as sans-IO code (the caller does all input, output and
timing): the loop that turns jittery arrivals into a tempo and a position, the rules for lock and
loss, and the commands that bring a transport to the source. The messages themselves are
[tutti-midi-spec](https://github.com/tutti-audio/tutti-midi-spec)'s. Ableton Link is GPL and would
be a repository of its own.

## Checks

```bash
cargo fmt --all --check
ci/check-revisions.sh Cargo.lock
ci/check-revisions-test.sh
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo clippy --workspace --all-targets --no-default-features --locked -- -D warnings
cargo test --workspace --all-features --locked
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --all-features --locked
cargo deny check
```

CI also builds each crate, with no features and with all, for `wasm32-unknown-unknown`,
`x86_64-unknown-none` and `thumbv7em-none-eabihf`. The last has no 64-bit atomics and no std.

`cargo test` compiles and runs the examples of the documentation and of the READMEs. The README of
the repository is compiled by `tutti-sync-midi`.

## Dependencies

The sibling tutti-audio repositories are git dependencies, pinned by revision. `Cargo.lock` takes
one revision of each repository, or the types do not unify; `ci/check-revisions.sh` checks it.

## Minimum Rust version

Rust 1.100, the toolchain `rust-toolchain.toml` pins. Raising it is a minor release.

## Releasing

The sibling crates are git dependencies until they are published, and crates.io refuses a crate
with a git dependency, so those of tutti-units, tutti-midi-spec and tutti-timeline are published
first.
