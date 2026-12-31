use core::num::NonZero;
use std::path::PathBuf;

use zirbana::quantities::Size;
use zirbana::reference::{Id, Kind};
use zirbana_service_manager::supervision::Limits;

use super::{Partial, operations, request};
use crate::Operator;
use crate::controller::{Settings, Status};

// --- [TYPES] ---------------------------------------------------------------------------

#[request(environment, "The environment to operate")]
pub struct Install {
    #[arg(help = "The controller machine, such as machine:operations")]
    pub machine: Id<{ Kind::Machine }>,
    #[arg(long, help = "Absolute path to a systemd environment file on the controller machine")]
    pub credentials: Option<PathBuf>,
    #[arg(long, help = "Absolute path on the controller machine for sealed credential files and other local inputs")]
    pub workspace: Option<PathBuf>,
    #[arg(long, help = "Memory available to the controller service, such as 2GiB")]
    pub memory: Option<Size>,
    #[arg(long, help = "Maximum processors available to the controller service")]
    pub cpus: Option<NonZero<u16>>,
    #[arg(long, help = "Maximum open file descriptors for the controller service")]
    pub files: Option<NonZero<u32>>,
}

#[request(environment, "The environment whose controller to remove")]
pub struct Remove {
    #[arg(help = "The controller machine, such as machine:operations")]
    pub machine: Id<{ Kind::Machine }>,
}

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    controller install: Change Install(machine, credentials, workspace, memory, cpus, files) =
        operator.install_controller(&machine, Settings { credentials, workspace, limits: Limits { memory: memory.map(|size| size.0), cpus, files } }) => Status,
        "Install a controller on a declared Linux machine, and ask the other controllers to follow with its engine and definition";
    controller status: Read Controllers = Operator::controllers => Status,
        "Show the controllers, their leader and engine versions, what is short of copies or machines, and the apps that wait for an import";
    controller update: Change Update = Operator::update_controllers => Status,
        "Ask all installed controllers to run this engine and definition, in place of those of the last installation or update";
    controller remove: Change Remove(machine) = operator.remove_controller(&machine) => Partial<Status>, "Withdraw a machine’s controller and remove its service";
}
