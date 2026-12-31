use core::num::NonZero;
use std::path::PathBuf;

use zirbana::quantities::Size;
use zirbana::reference::{Address, Id, Kind};
use zirbana_service_manager::supervision::Limits;

use super::operations;
use crate::controller::{Settings, Status};
use crate::releases::machines::updates::MaintenanceReport;

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    machine status: Read Machines(environment) = |operator| operator.machines() => MachineReport, "Show the state of each machine, what a step waits for and which data awaits a restore";

    machine drain: Change Drain(environment) {
        #[arg(help = "The machine to take out of service, such as machine:web")]
        machine: Id<{ Kind::Machine }>,
        #[arg(long, help = "Switch its server off once its work has left")]
        off: bool,
    } = |operator| operator.drain_machine(&machine, off) => MachineReport, "Take a machine out of service and move what can move";

    machine return: Change Return(environment) {
        #[arg(help = "The machine to bring back into service, such as machine:web")]
        machine: Id<{ Kind::Machine }>,
    } = |operator| operator.readmit_machine(&machine) => MachineReport, "Bring a machine back into service";

    machine fence: Replace Fence(environment) {
        #[arg(help = "The machine that is lost, such as machine:web")]
        machine: Id<{ Kind::Machine }>,
        #[arg(long, help = "State that it is switched off already, where no supplier can prove or do it")]
        off: bool,
    } = |operator| operator.fence_machine(&machine, off) => MachineReport, "State that a machine is lost, so nothing of it can write again";

    machine replace: Replace Replace(environment) {
        #[arg(help = "The machine to put on a new server, such as machine:web")]
        machine: Id<{ Kind::Machine }>,
        #[arg(long, value_name = "ADDRESS", help = "Give up data of the lost server that no archive holds, such as app:shop/volume:cache")]
        abandon: Vec<Address>,
        #[arg(long, help = "Order the new server and give the former one back, which serves until the new one answers")]
        apply: bool,
    } = |operator| operator.replace_server(&machine, abandon.into_iter().collect(), apply) => Replacement, "Show what a new server in the place of a lost one brings back, or order it";

    maintain: Change Maintenance(environment) = |operator| operator.maintain_machines() => MaintenanceReport, "Apply pending host updates during the declared maintenance window";

    cluster status: Read Clusters(environment) = |operator| operator.clusters() => ClusterReport,
        "Show the members of each cluster the engine installed, their release and their snapshots";

    cluster snapshot: Create SnapshotCluster(environment) {
        #[arg(help = "The cluster, such as cluster:own")]
        cluster: Id<{ Kind::Cluster }>,
    } = |operator| operator.snapshot_cluster(&cluster) => TakenSnapshot, "Take a snapshot of a cluster's state on one of its servers";

    cluster rotate: Change RotateCluster(environment) {
        #[arg(help = "The cluster, such as cluster:own")]
        cluster: Id<{ Kind::Cluster }>,
        #[arg(long, help = "Draw another token and restart K3s on the members, one at a time")]
        apply: bool,
    } = |operator| operator.rotate_cluster(&cluster, apply) => Rotation, "Show what another token for a cluster changes, or draw one and give it to every member";

    cluster recover: Replace RecoverCluster(environment) {
        #[arg(help = "The cluster, such as cluster:own")]
        cluster: Id<{ Kind::Cluster }>,
        #[arg(help = "The snapshot to go back to, as `zirbana cluster status` names it")]
        snapshot: String,
        #[arg(long, help = "End K3s on every member and replace the state of the cluster")]
        apply: bool,
    } = |operator| operator.recover_cluster(&cluster, &snapshot, apply) => Recovery, "Show what a cluster's return to a snapshot does, or carry it out";

    controller status: Read Controllers(environment) = |operator| operator.controllers() => Status,
        "Show the controllers, their leader and engine versions, what is short of copies or machines, and the apps that wait for an import";

    controller install: Change InstallController(environment, "The environment to operate") {
        #[arg(help = "The controller machine, such as machine:operations")]
        machine: Id<{ Kind::Machine }>,
        #[arg(long, help = "Absolute path to a systemd environment file on the controller machine")]
        credentials: Option<PathBuf>,
        #[arg(long, help = "Absolute path on the controller machine for sealed credential files and other local inputs")]
        workspace: Option<PathBuf>,
        #[arg(long, help = "Memory available to the controller service, such as 2GiB")]
        memory: Option<Size>,
        #[arg(long, help = "Maximum processors available to the controller service")]
        cpus: Option<NonZero<u16>>,
        #[arg(long, help = "Maximum open file descriptors for the controller service")]
        files: Option<NonZero<u32>>,
    } = |operator| operator.install_controller(&machine, Settings { credentials, workspace, limits: Limits { memory: memory.map(|Size(bytes)| bytes), cpus, files } }) => Status,
        "Install a controller on a declared Linux machine, and ask the other controllers to follow with its engine and definition";

    controller update: Change UpdateControllers(environment) = |operator| operator.update_controllers() => Status,
        "Ask all installed controllers to run this engine and definition, in place of those of the last installation or update";

    controller remove: Change RemoveController(environment, "The environment whose controller to remove") {
        #[arg(help = "The controller machine, such as machine:operations")]
        machine: Id<{ Kind::Machine }>,
    } = |operator| operator.remove_controller(&machine) => Status, "Withdraw a machine’s controller and remove its service";
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use crate::clusters::reports::{ClusterReport, ClusterStatus, MemberStatus, Recovery, Rotation, TakenSnapshot};
pub use crate::controller::machines::{ClosedEntrance, MachineReport, MachineStatus, MountStatus, NextServer, Replacement, SelectedArchive, SelectedSource};
