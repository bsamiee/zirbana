//! Drivers make resources real: each one reads a live system, compares, and changes it.

use zirbana_store as _;
use zirbana_types as _;

mod docker;
mod fetch;
mod git;
mod machine;
mod network;
mod ssh;
mod supervisor;
mod vendor;
