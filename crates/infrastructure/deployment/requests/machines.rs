use zirbana::reference::{Address, Id, Kind};

use super::{Partial, operations, request};
use crate::Operator;

// --- [TYPES] ---------------------------------------------------------------------------

#[request(environment)]
pub struct Drain {
    #[arg(help = "The machine to take out of service, such as machine:web")]
    pub machine: Id<{ Kind::Machine }>,
    #[arg(long, help = "Switch its server off once its work has left")]
    #[serde(default)]
    pub off: bool,
}

#[request(environment)]
pub struct Fence {
    #[arg(help = "The machine that is lost, such as machine:web")]
    pub machine: Id<{ Kind::Machine }>,
    #[arg(long, help = "State that it is switched off already, where no supplier can prove or do it")]
    #[serde(default)]
    pub off: bool,
}

#[request(environment)]
pub struct Return {
    #[arg(help = "The machine to bring back into service, such as machine:web")]
    pub machine: Id<{ Kind::Machine }>,
}

#[request(environment)]
pub struct Replace {
    #[arg(help = "The machine to put on a new server, such as machine:web")]
    pub machine: Id<{ Kind::Machine }>,
    #[arg(long, value_name = "ADDRESS", help = "Give up data of the lost server that no archive holds, such as app:shop/volume:cache")]
    #[serde(default)]
    pub abandon: Vec<Address>,
    #[arg(long, help = "Order the new server and give the former one back, which serves until the new one answers")]
    #[serde(default)]
    pub apply: bool,
}

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    machine status: Read Status = Operator::machines => MachineReport, "Show the state of each machine, what a step waits for and which data awaits a restore";
    machine drain: Change Drain(machine, off) = operator.drain_machine(&machine, off) => Partial<MachineReport>, "Take a machine out of service and move what can move";
    machine return: Change Return(machine) = operator.readmit_machine(&machine) => Partial<MachineReport>, "Bring a machine back into service";
    machine fence: Replace Fence(machine, off) = operator.fence_machine(&machine, off) => Partial<MachineReport>, "State that a machine is lost, so nothing of it can write again";
    machine replace: Replace Replace(machine, abandon, apply) = operator.replace_server(&machine, abandon.into_iter().collect(), apply) => Partial<Replacement>,
        "Show what a new server in the place of a lost one brings back, or order it";
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use crate::controller::machines::{ClosedEntrance, MachineReport, MachineStatus, MountStatus, NextServer, Replacement, SelectedArchive, SelectedSource};
