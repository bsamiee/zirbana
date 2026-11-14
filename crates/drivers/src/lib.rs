//! Docker, machine, supervisor, vendor, network, cluster, and helper programs: one module each.

use zirbana_plan as _;
use zirbana_store as _;

mod cluster;
mod colima;
mod docker;
mod machine;
mod network;
mod pg_schema_diff;
mod supervisor;
mod tofu;
mod vendor;
