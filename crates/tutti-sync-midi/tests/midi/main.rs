//! The MIDI readers, from constructed messages and arrival times.

#[path = "../../../tutti-sync/tests/sync/random.rs"]
mod random;

mod device;
mod device_give_back;
mod device_order;
mod leader;
mod mmc;
mod mmc_leader;
mod mtc;
mod mtc_leader;
mod mtc_out;
mod no_alloc;
mod packet;
mod reader;
