// --- [MODULES] -------------------------------------------------------------------------

mod failpoint;
mod runtime;
mod schedule;
pub mod wire;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use failpoint::{Failpoint, Fault, Pause, Paused, SweepError, Unreached, sweep};
pub use runtime::{block_on, block_on_paused};
pub use schedule::{Schedule, cancel_after, preempt_after};
