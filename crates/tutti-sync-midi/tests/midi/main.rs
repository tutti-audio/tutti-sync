//! The MIDI readers, from constructed messages and arrival times.

#[path = "../../../tutti-sync/tests/sync/random.rs"]
mod random;

mod leader;
mod mtc;
mod mtc_leader;
mod no_alloc;
mod reader;
