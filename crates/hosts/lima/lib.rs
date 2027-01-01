#![feature(default_field_values, mut_restriction)]

// --- [MODULES] -------------------------------------------------------------------------

mod disks;
mod events;
mod instances;
mod limactl;
mod template;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use disks::Disk;
pub use events::Requirement;
pub use instances::{Change, Instance, Login, Plan, Status};
pub use limactl::{Capabilities, Lima, LimaError};
pub use template::{Allocation, Containerd, Driver, Mount, PortForward, Provision, Template};
