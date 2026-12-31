#![feature(exitcode_exit_method)]

// --- [MODULES] -------------------------------------------------------------------------

mod failpoint;
mod runtime;
mod schedule;
pub mod wire;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use failpoint::{Failpoint, Fault, Interleaving, Pause, Paused, SweepError, Unreached, interleave, sweep};
pub use runtime::{block_on, block_on_paused, child_process};
pub use schedule::{Schedule, cancel_after};
