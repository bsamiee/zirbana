use core::fmt::{self, Display, Formatter};
use core::net::IpAddr;
use core::time::Duration;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::nev;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::machine::Machine;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind};
use zirbana_accounts::ObjectReference;
use zirbana_monitoring::contact::Contact;
use zirbana_provisioning::record::{Record, Request, Waiting};
use zirbana_volumes::mounts::Source;
use zirbana_volumes::{Export, Transport};

use crate::DeploymentError;
use crate::operator::Operator;
use crate::state::Snapshot;
use crate::state::availability::{Availability, AwaitedSource, Confirmation, Fenced, HostUpdate};
use crate::state::work::continuity::Data;
use crate::state::work::filesystems::{FilesystemMount, FilesystemServer};
use crate::state::work::lifecycle::{MachineChange, MachineLoss, MachineOperation, MachineStage};
use crate::state::work::routes::{Withdrawal, WithdrawalCause};
use crate::state::work::steps::StepKind;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CONDITION]

#[derive(Debug, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(rename_all = "camelCase")]
#[display("Machines of {environment}\n{}", machines.iter().format_with("", |(machine, condition), out| out(&format_args!("  {machine} is {condition}"))))]
pub struct MachineReport {
    pub environment: Name,
    pub machines: BTreeMap<Id<{ Kind::Machine }>, MachineStatus>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MachineStatus {
    #[serde(flatten)]
    pub availability: Availability,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stage: Option<Cow<'static, str>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waiting: Option<Waiting>,
    pub requires_action: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub successor: Option<NextServer>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub fences: BTreeMap<Address, Fenced>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub awaiting: Vec<Data>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated: Option<HostUpdate>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub contact: Option<Contact<Id<{ Kind::Machine }>, Id<{ Kind::Machine }>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entrance: Option<ClosedEntrance>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mounts: Vec<MountStatus>,
    pub misses_controller: bool,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(rename_all = "camelCase")]
#[display("{filesystem} {} {server}{}, {encryption}", if *is_mounted { "is mounted from" } else { "waits for its mount from" }, address.map_or_default(|address| format!(" at {address}")))]
pub struct MountStatus {
    pub filesystem: Address,
    pub server: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub address: Option<IpAddr>,
    pub encryption: String,
    pub is_mounted: bool,
}

impl MountStatus {
    fn of(state: &Snapshot, address: &Address, on: &Name) -> Option<Self> {
        let StepKind::Mount(name, machine) = StepKind::of(address)? else { return None };
        let id = Id::<{ Kind::SharedFilesystem }>::try_from(name.clone()).ok()?;
        let (filesystem, mounted) = (Address::from(&id), state.outputs::<FilesystemMount>(address).filter(|_| machine == on)?);
        let server = match &state.work_of::<FilesystemMount>(address)?.server {
            FilesystemServer::Machine(server) => server.to_string(),
            FilesystemServer::External(location) => location.to_string(),
            FilesystemServer::Supplier => mounted.target.as_ref().unwrap_or(&filesystem).to_string(),
        };
        let encryption = match &mounted.mount.source {
            Source::Nfs(Export { transport: Transport::Plain { network }, .. }) => network.to_string(),
            Source::Nfs(_) | Source::Device(_) => "encrypted with TLS".to_owned(),
        };
        let is_mounted = state.is_mounted(&id, on);
        Some(Self { filesystem, server, address: mounted.address, encryption, is_mounted })
    }
}

#[derive(Debug, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(rename_all = "camelCase")]
#[display("its entrance is out of service since {since}, as {cause}. {returns}")]
pub struct ClosedEntrance {
    pub cause: WithdrawalCause,
    #[schemars(with = "String")]
    pub since: Timestamp,
    pub returns: Cow<'static, str>,
}

impl ClosedEntrance {
    fn new(Withdrawal { cause, at, .. }: &Withdrawal, is_watched: bool) -> Self {
        let returns = match cause {
            WithdrawalCause::Lost | WithdrawalCause::Leaving => "It comes back with its machine",
            WithdrawalCause::Unserving { .. } if is_watched => "It comes back once its proxy answers",
            WithdrawalCause::Unreached { .. } if is_watched => "It comes back once a controller reaches it",
            WithdrawalCause::Unserving { .. } | WithdrawalCause::Unreached { .. } => "The next `zirbana apply` that opens its proxy brings it back",
            WithdrawalCause::Undeclared => "The next `zirbana apply` closes it",
            WithdrawalCause::Requested { .. } => "It stays out until a person brings it back",
        };
        Self { cause: cause.clone(), since: *at, returns: returns.into() }
    }
}

#[derive(Debug, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(rename_all = "camelCase")]
#[display("{} takes its place. Both are paid for until the former one is given back", id.as_ref().map_or_else(|| "a new server, on order now,".to_owned(), |id| format!("server {id}")))]
pub struct NextServer {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

impl NextServer {
    fn of(stage: &MachineStage, present: Option<&ObjectReference>) -> Option<Self> {
        match stage {
            MachineStage::Ordering { .. } => Some(Self { id: None }),
            MachineStage::Dismissing { .. } => None,
            stage => stage.properties().successor.filter(|successor| present != Some(&successor.object)).map(|successor| Self { id: Some(successor.object.identity.id.clone()) }),
        }
    }
}

struct Observations {
    state: Snapshot,
    contacts: BTreeMap<Id<{ Kind::Machine }>, Contact<Id<{ Kind::Machine }>, Id<{ Kind::Machine }>>>,
    controllers: Option<super::Status>,
}

impl Observations {
    async fn read(operator: &Operator<'_>) -> Result<Self, DeploymentError> {
        let (state, controllers) = (operator.state().await?, operator.shared_controllers().await?);
        let contacts = OptionFuture::from(controllers.as_ref().map(|_| operator.contacts())).await.transpose()?;
        Ok(Self { state, contacts: contacts.map_or_default(|contacts| contacts.machines), controllers })
    }

    fn status(&self, machine: &Machine) -> MachineStatus {
        let (state, address) = (&self.state, Address::from(&machine.id));
        let (open, ordering) = (state.machine_operation(machine.id.name()), state.record(&address).and_then(Record::open));
        let successor = open.and_then(|open| NextServer::of(open.stage?, state.object(&address)));
        let condition = state.condition(machine.id.name()).cloned().unwrap_or_default();
        let waiting = ordering.into_iter().chain(open.map(|open| open.request)).filter_map(Request::waiting).max_by_key(Waiting::requires_action);
        let requires_action = waiting.as_ref().is_some_and(Waiting::requires_action);
        let withdrawal = state.entrance(&machine.id).and_then(|entrance| entrance.withdrawal.as_ref());
        let is_watched = self.controllers.as_ref().is_some_and(|controllers| !controllers.machines.is_empty());
        MachineStatus {
            availability: state.availability(machine),
            stage: open.and_then(|open| open.stage).map(|stage| stage.stage().into()),
            waiting,
            requires_action,
            successor,
            fences: condition.fences,
            awaiting: condition.awaiting.into_keys().collect(),
            updated: condition.updated,
            contact: self.contacts.get(&machine.id).filter(|contact| !matches!(contact, Contact::Reachable { .. })).cloned(),
            entrance: withdrawal.map(|withdrawal| ClosedEntrance::new(withdrawal, is_watched)),
            mounts: state.records.keys().filter_map(|address| MountStatus::of(state, address, machine.id.name())).collect(),
            misses_controller: self.controllers.as_ref().is_some_and(|controllers| controllers.silent.contains_key(machine.id.name())),
        }
    }
}

impl Display for MachineStatus {
    fn fmt(&self, out: &mut Formatter<'_>) -> fmt::Result {
        let Self { availability, stage, waiting, requires_action, successor, fences, awaiting, updated, contact, entrance, mounts, misses_controller } = self;
        writeln!(out, "{availability}")?;
        stage.iter().try_for_each(|stage| writeln!(out, "    now {stage}"))?;
        let waits = if *requires_action { "needs you" } else { "waits" };
        waiting.iter().try_for_each(|Waiting { since, reason, .. }| writeln!(out, "    {waits} since {since}, as {reason}"))?;
        successor.iter().try_for_each(|successor| writeln!(out, "    {successor}"))?;
        fences.iter().try_for_each(|(writer, Fenced { evidence, at })| writeln!(out, "    {writer} is fenced since {at}, as {evidence}"))?;
        awaiting.iter().try_for_each(|data| writeln!(out, "    {data} waits for `zirbana backup restore`"))?;
        updated.iter().try_for_each(|update| writeln!(out, "    {update}"))?;
        contact.iter().try_for_each(|contact| writeln!(out, "    {contact}"))?;
        entrance.iter().try_for_each(|entrance| writeln!(out, "    {entrance}"))?;
        mounts.iter().try_for_each(|mount| writeln!(out, "    {mount}"))?;
        if *misses_controller { writeln!(out, "    its controller does not report. Install it again with `zirbana controller install`") } else { Ok(()) }
    }
}

// --- [REPLACEMENT]

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Replacement {
    pub environment: Name,
    pub machine: Id<{ Kind::Machine }>,
    #[serde(flatten)]
    pub status: MachineStatus,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub archives: Vec<SelectedArchive>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub abandoned: BTreeSet<Address>,
    pub is_only_entrance: bool,
    pub is_planned: bool,
    pub applied: bool,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SelectedArchive {
    pub data: Data,
    #[serde(flatten)]
    pub source: SelectedSource,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum SelectedSource {
    #[display("{taken}, archive {archive}")]
    Archive {
        archive: Uuid,
        #[schemars(with = "String")]
        taken: Timestamp,
    },
    #[display("{until}, on timeline {timeline} of the continuous archive of its server")]
    Continuous {
        #[schemars(with = "String")]
        until: Timestamp,
        timeline: u32,
        base_backup: String,
    },
}

impl From<AwaitedSource> for SelectedSource {
    fn from(source: AwaitedSource) -> Self {
        match source {
            AwaitedSource::Archive(archive) => Self::Archive { archive: archive.id, taken: archive.captured },
            AwaitedSource::Continuous { recovery, until } => Self::Continuous { until, timeline: recovery.timeline(), base_backup: recovery.backup().label.clone() },
        }
    }
}

impl Display for Replacement {
    fn fmt(&self, out: &mut Formatter<'_>) -> fmt::Result {
        let Self { environment, machine, status, archives, abandoned, is_only_entrance, is_planned, applied } = self;
        write!(out, "{machine} in {environment} is {status}")?;
        archives.iter().try_for_each(|SelectedArchive { data, source }| writeln!(out, "  {data} goes back to {source}"))?;
        if !archives.is_empty() {
            writeln!(out, "  What was written there after these times is lost with the machine")?;
        }
        abandoned.iter().try_for_each(|owner| writeln!(out, "  {owner} is given up"))?;
        if *is_only_entrance {
            writeln!(out, "  It is the only entrance, so all hostnames are offline until the new server serves them")?;
        }
        let order = if *is_planned {
            "orders the new server first and gives the former one back once the new one answers. Both are paid for meanwhile"
        } else {
            "gives the former server back and orders the new one"
        };
        if *applied { Ok(()) } else { writeln!(out, "Nothing was changed. `--apply` {order}") }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Operator<'_> {
    pub async fn machines(&self) -> Result<MachineReport, DeploymentError> {
        let observed = Observations::read(self).await?;
        Ok(MachineReport { environment: self.name().clone(), machines: self.environment.machines.iter().map(|machine| (machine.id.clone(), observed.status(machine))).collect() })
    }

    pub async fn drain_machine(&self, id: &Id<{ Kind::Machine }>, switches_off: bool) -> Result<(MachineReport, Option<DeploymentError>), DeploymentError> {
        self.report_change(id, async |machine, patience| self.change_machine(machine, Some(MachineChange::Drain { off: switches_off }.into()), patience).await).await
    }

    pub async fn fence_machine(&self, id: &Id<{ Kind::Machine }>, is_off: bool) -> Result<(MachineReport, Option<DeploymentError>), DeploymentError> {
        let confirmation = Confirmation::Operator { holder: self.host.claimant(format_args!("fence {id}")), is_off };
        self.report_change(id, async |machine, patience| self.change_machine(machine, Some(MachineLoss { since: Timestamp::now(), confirmation, .. }.into()), patience).await).await
    }

    pub async fn readmit_machine(&self, id: &Id<{ Kind::Machine }>) -> Result<(MachineReport, Option<DeploymentError>), DeploymentError> {
        let reason = format!("{} brought it back", self.host.claimant(format_args!("return {id}")));
        self.report_change(id, async |machine, patience| self.return_machine(machine, &reason, patience).await).await
    }

    pub async fn replace_server(&self, id: &Id<{ Kind::Machine }>, abandoned: BTreeSet<Address>, is_applied: bool) -> Result<(Replacement, Option<DeploymentError>), DeploymentError> {
        let (machine, state) = (self.require(id)?, self.state().await?);
        let requested = self.replacement(&state, machine, &abandoned).await?;
        let open = state.machine_operation(id.name()).map(|open| open.operation);
        let is_planned = requested.as_ref().or(open).is_some_and(|operation| matches!(operation, MachineOperation::Change(MachineChange::Replacement)));
        let selected = self.select_archives(&state, id, &abandoned).await?.map_or_default(|(_, archives)| archives);
        let archives = selected.into_iter().map(|(data, selected)| SelectedArchive { data, source: selected.source.into() }).collect();
        let is_only_entrance = state.is_only_entrance(id);
        let (status, failure) = if is_applied {
            self.observe_change(machine, async |machine, patience| self.change_machine(machine, requested, patience).await).await?
        } else {
            (Observations::read(self).await?.status(machine), None)
        };
        Ok((Replacement { environment: self.name().clone(), machine: id.clone(), status, archives, abandoned, is_only_entrance, is_planned, applied: is_applied }, failure))
    }

    async fn report_change(
        &self,
        id: &Id<{ Kind::Machine }>,
        change: impl AsyncFnOnce(&Machine, Option<Duration>) -> Result<(), DeploymentError>,
    ) -> Result<(MachineReport, Option<DeploymentError>), DeploymentError> {
        let (status, failure) = self.observe_change(self.require(id)?, change).await?;
        Ok((MachineReport { environment: self.name().clone(), machines: BTreeMap::from([(id.clone(), status)]) }, failure))
    }

    async fn observe_change(
        &self,
        machine: &Machine,
        change: impl AsyncFnOnce(&Machine, Option<Duration>) -> Result<(), DeploymentError>,
    ) -> Result<(MachineStatus, Option<DeploymentError>), DeploymentError> {
        let is_active = |status: &super::ControllerStatus| matches!(status.report, super::ControllerReport::Reported { active: true, .. });
        let controllers = self.shared_controllers().await?;
        let is_operated = controllers.is_some_and(|controllers| controllers.machines.iter().any(|(controller, status)| is_active(status) && controller != machine.id.name()));
        let failure = change(machine, is_operated.then_some(Duration::ZERO)).await.err();
        let status = match Observations::read(self).await {
            Ok(observed) => observed.status(machine),
            Err(unread) => {
                return Err(match failure {
                    Some(failure) => nev![failure, unread].into(),
                    None => unread,
                });
            }
        };
        let failure = failure.and_then(|failure| match (failure.is_awaited(), status.requires_action) {
            (true, true) => Some(DeploymentError::Unresolved("the change of this machine")),
            (true, false) if is_operated || status.waiting.is_some() => None,
            (true | false, _) => Some(failure),
        });
        Ok((status, failure))
    }

    async fn shared_controllers(&self) -> Result<Option<super::Status>, DeploymentError> { OptionFuture::from(self.document.state.as_ref().map(|_| self.controllers())).await.transpose() }
}
