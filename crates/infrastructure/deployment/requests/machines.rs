use core::fmt::{self, Display, Formatter};
use core::net::IpAddr;
use core::time::Duration;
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
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_accounts::ObjectReference;
use zirbana_monitoring::contact::Contact;
use zirbana_provisioning::record::{Record, Waiting};
use zirbana_volumes::mounts::Source;
use zirbana_volumes::{Export, Transport};

use super::{Answered, Operation, Reply, Single, declared, operations};
use crate::DeploymentError;
use crate::continuity::lost_machine;
use crate::controller;
use crate::definition::target;
use crate::host::{Host, Run};
use crate::machines::filesystems;
use crate::observation::contacts;
use crate::operator::Operator;
use crate::releases::machines::{self, changes, recovery};
use crate::state::Snapshot;
use crate::state::availability::{Availability, AwaitedSource, Confirmation, Fenced, HostUpdate};
use crate::state::work::continuity::Data;
use crate::state::work::filesystems::{FilesystemMount, FilesystemServer};
use crate::state::work::lifecycle::{ChangeStage, MachineChange, MachineLoss};
use crate::state::work::routes::{Withdrawal, WithdrawalCause};
use crate::state::work::{Receipt, Resource, Staged};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REQUESTS]

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Status {
    #[arg(help = "The named environment")]
    pub environment: Name,
}

impl Operation for Status {
    type Answer<'answer> = Single<MachineReport>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment } = self;
        declared(lifetime, host, Some(&environment), async |run, document| {
            let named = target::environment(document, &environment)?;
            let machines = Observations::read(run, &Operator::connecting(run, document, Some(named), host)).await?;
            let machines = named.machines.iter().map(|machine| (machine.id.clone(), machines.status(machine))).collect();
            reply.send(&MachineReport { environment: environment.clone(), machines })
        })
        .await
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Drain {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[arg(help = "The machine to take out of service, such as machine:web")]
    pub machine: Id<{ Kind::Machine }>,
    #[arg(long, help = "Switch its server off once its work has left")]
    #[serde(default)]
    pub off: bool,
}

impl Operation for Drain {
    type Answer<'answer> = Single<MachineReport>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment, machine, off } = self;
        let draining = async |run: &Run, operator: &Operator<'_>, machine: &Machine, patience| machines::proceed(run, operator, machine, Some(MachineChange::Drain { off }.into()), patience).await;
        changed((lifetime, host), (&environment, &machine), reply, draining).await
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Fence {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[arg(help = "The machine that is lost, such as machine:web")]
    pub machine: Id<{ Kind::Machine }>,
    #[arg(long, help = "State that it is switched off already, where no supplier can prove or do it")]
    #[serde(default)]
    pub off: bool,
}

impl Operation for Fence {
    type Answer<'answer> = Single<MachineReport>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment, machine, off } = self;
        let holder = host.claimant(format_args!("fence {machine}"));
        let fencing = async |run: &Run, operator: &Operator<'_>, machine: &Machine, patience| {
            let loss = MachineLoss { since: Timestamp::now(), confirmation: Confirmation::Operator { holder: holder.clone(), is_off: off }, abandons: None, resumes: None };
            machines::proceed(run, operator, machine, Some(loss.into()), patience).await
        };
        changed((lifetime, host), (&environment, &machine), reply, fencing).await
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Return {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[arg(help = "The machine to bring back into service, such as machine:web")]
    pub machine: Id<{ Kind::Machine }>,
}

impl Operation for Return {
    type Answer<'answer> = Single<MachineReport>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment, machine } = self;
        let reason = format!("{} brought it back", host.claimant(format_args!("return {machine}")));
        let returning = async |run: &Run, operator: &Operator<'_>, machine: &Machine, patience| changes::withdraw(run, operator, machine, &reason, patience).await;
        changed((lifetime, host), (&environment, &machine), reply, returning).await
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Replace {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[arg(help = "The machine to put on a new server, such as machine:web")]
    pub machine: Id<{ Kind::Machine }>,
    #[arg(long, value_name = "ADDRESS", help = "Give up data of the lost server that no archive holds, such as app:shop/volume:cache")]
    #[serde(default)]
    pub abandon: Vec<Address>,
    #[arg(long, help = "Order the new server and give the former one back, which serves until the new one answers")]
    #[serde(default)]
    pub apply: bool,
}

impl Operation for Replace {
    type Answer<'answer> = Single<Replacement>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment, machine, abandon, apply } = self;
        let abandon = abandon.into_iter().collect::<BTreeSet<_>>();
        declared(lifetime, host, Some(&environment), async |run, document| {
            let named = target::environment(document, &environment)?;
            let (operator, replaced) = (Operator::connecting(run, document, Some(named), host).access(run).await?, target::machine(named, &machine)?);
            let state = operator.state().await?;
            let is_planned = recovery::is_planned(&operator, named, &state, replaced).await?;
            recovery::require_replaceable(&state, replaced, is_planned)?;
            let selected = lost_machine::select(run, &operator, &state, &machine, &abandon).await?.map_or_default(|(_, archives)| archives);
            let archives = selected.into_iter().map(|(data, selected)| SelectedArchive { data, source: selected.source.into() }).collect();
            let is_only_entrance = state.is_only_entrance(&machine);
            let (status, failure) = if apply {
                progressed(run, &operator, replaced, async |run, operator, machine, patience| recovery::replace(run, operator, machine, &abandon, patience).await).await?
            } else {
                (Observations::read(run, &operator).await?.status(replaced), None)
            };
            let (environment, machine, abandoned) = (environment.clone(), machine.clone(), abandon.clone());
            reply.send_partial(Replacement { environment, machine, status, archives, abandoned, is_only_entrance, is_planned, applied: apply }, |_| failure)
        })
        .await
    }
}

// --- [REPORTS]

#[derive(Debug, Serialize, JsonSchema, derive_more::Display)]
#[serde(rename_all = "camelCase")]
#[display("Machines of {environment}\n{}", machines.iter().format_with("", |(machine, condition), out| out(&format_args!("  {machine} is {condition}"))))]
pub struct MachineReport {
    pub environment: Name,
    pub machines: BTreeMap<Id<{ Kind::Machine }>, MachineStatus>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MachineStatus {
    #[serde(flatten)]
    pub availability: Availability,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stage: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waiting: Option<Waiting>,
    pub requires_action: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub successor: Option<NextServer>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub fences: BTreeMap<Address, Fenced>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub awaiting: Vec<Data>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated: Option<HostUpdate>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub contact: Option<Contact<Id<{ Kind::Machine }>, Id<{ Kind::Machine }>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entrance: Option<ClosedEntrance>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub mounts: Vec<MountStatus>,
    pub misses_controller: bool,
}

#[derive(Debug, Serialize, JsonSchema, derive_more::Display)]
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
        let [filesystem @ Segment::SharedFilesystem(_), Segment::Machine(machine)] = address.segments() else { return None };
        let (filesystem, mounted) = (Address::from(filesystem.clone()), state.outputs::<FilesystemMount>(address).filter(|_| machine == on)?);
        let server = match &state.work(address).and_then(FilesystemMount::work)?.server {
            FilesystemServer::Machine(server) => server.to_string(),
            FilesystemServer::External(location) => location.to_string(),
            FilesystemServer::Supplier => mounted.target.as_ref().unwrap_or(&filesystem).to_string(),
        };
        let encryption = match &mounted.mount.source {
            Source::Nfs(Export { transport: Transport::Plain { network }, .. }) => network.to_string(),
            Source::Nfs(_) | Source::Device(_) => "encrypted with TLS".to_owned(),
        };
        let is_mounted = filesystems::stands(state, &(&filesystem).try_into().ok()?, on);
        Some(Self { filesystem, server, address: mounted.address, encryption, is_mounted })
    }
}

#[derive(Debug, Serialize, JsonSchema, derive_more::Display)]
#[serde(rename_all = "camelCase")]
#[display("its entrance is out of service since {since}, as {cause}. {returns}")]
pub struct ClosedEntrance {
    pub cause: WithdrawalCause,
    #[schemars(with = "String")]
    pub since: Timestamp,
    pub returns: &'static str,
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
        Self { cause: cause.clone(), since: *at, returns }
    }
}

#[derive(Debug, Serialize, JsonSchema, derive_more::Display)]
#[serde(rename_all = "camelCase")]
#[display("{} takes its place. Both are paid for until the former one is given back", id.as_ref().map_or_else(|| "a new server, on order now,".to_owned(), |id| format!("server {id}")))]
pub struct NextServer {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

impl NextServer {
    fn of(receipt: &Receipt, present: Option<&ObjectReference>) -> Option<Self> {
        let Receipt::MachineChange(stage) = receipt else { return None };
        match stage {
            ChangeStage::Ordering { .. } => Some(Self { id: None }),
            ChangeStage::Dismissing { .. } => None,
            stage => stage.successor().filter(|successor| present != Some(&successor.object)).map(|successor| Self { id: Some(successor.object.identity.id.clone()) }),
        }
    }
}

struct Observations {
    state: Snapshot,
    contacts: BTreeMap<Id<{ Kind::Machine }>, Contact<Id<{ Kind::Machine }>, Id<{ Kind::Machine }>>>,
    controllers: Option<controller::Status>,
}

impl Observations {
    async fn read(run: &Run, operator: &Operator<'_>) -> Result<Self, DeploymentError> {
        let (state, controllers) = (operator.state().await?, controllers(run, operator).await?);
        let contacts = OptionFuture::from(operator.environment.filter(|_| controllers.is_some()).map(|named| contacts(operator, named))).await.transpose()?;
        Ok(Self { state, contacts: contacts.map_or_default(|contacts| contacts.machines), controllers })
    }

    fn status(&self, machine: &Machine) -> MachineStatus {
        let (state, address) = (&self.state, Address::from(&machine.id));
        let successor = |receipt: &Receipt| NextServer::of(receipt, state.object(&address));
        let successor = state.record(&address.operation()).and_then(|record| record.open()?.receipt.as_ref()).and_then(successor);
        let [open, ordering] = [address.operation(), address].map(|address| state.record(&address).and_then(Record::open));
        let condition = state.condition(machine.id.name()).cloned().unwrap_or_default();
        let receipt = open.and_then(|request| request.receipt.as_ref());
        let waiting = ordering.into_iter().chain(open).filter_map(|request| request.waiting.clone()).max_by_key(Waiting::requires_action);
        let requires_action = waiting.as_ref().is_some_and(Waiting::requires_action);
        let withdrawal = state.entrance(&machine.id).and_then(|entrance| entrance.withdrawal.as_ref());
        let is_watched = self.controllers.as_ref().is_some_and(|controllers| !controllers.machines.is_empty());
        MachineStatus {
            availability: state.availability(machine),
            stage: receipt.map(Staged::stage),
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

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Replacement {
    pub environment: Name,
    pub machine: Id<{ Kind::Machine }>,
    #[serde(flatten)]
    pub status: MachineStatus,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub archives: Vec<SelectedArchive>,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub abandoned: BTreeSet<Address>,
    pub is_only_entrance: bool,
    pub is_planned: bool,
    pub applied: bool,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SelectedArchive {
    pub data: Data,
    #[serde(flatten)]
    pub source: SelectedSource,
}

#[derive(Debug, Serialize, JsonSchema, derive_more::Display)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum SelectedSource {
    #[display("{taken}, archive {archive}")]
    Archive {
        archive: Uuid,
        #[schemars(with = "String")]
        taken: Timestamp,
    },
    #[display("{until}, where the continuous archive of its server ends on timeline {timeline}")]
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

async fn changed<O: for<'answer> Operation<Answer<'answer> = Single<MachineReport>>>(
    (lifetime, host): (&Run, &Host),
    (environment, machine): (&Name, &Id<{ Kind::Machine }>),
    reply: Reply<'_, O>,
    change: impl AsyncFn(&Run, &Operator<'_>, &Machine, Option<Duration>) -> Result<(), DeploymentError>,
) -> Result<Answered, DeploymentError> {
    declared(lifetime, host, Some(environment), async |run, document| {
        let named = target::environment(document, environment)?;
        let operator = Operator::connecting(run, document, Some(named), host).access(run).await?;
        let (status, failure) = progressed(run, &operator, target::machine(named, machine)?, change).await?;
        reply.send_partial(MachineReport { environment: environment.clone(), machines: BTreeMap::from([(machine.clone(), status)]) }, |_| failure)
    })
    .await
}

async fn progressed(
    run: &Run,
    operator: &Operator<'_>,
    machine: &Machine,
    change: impl AsyncFnOnce(&Run, &Operator<'_>, &Machine, Option<Duration>) -> Result<(), DeploymentError>,
) -> Result<(MachineStatus, Option<DeploymentError>), DeploymentError> {
    let is_active = |status: &controller::MachineStatus| matches!(status, controller::MachineStatus::Reported { active: true, .. });
    let is_operated = controllers(run, operator).await?.is_some_and(|controllers| controllers.machines.iter().any(|(controller, status)| is_active(status) && controller != machine.id.name()));
    let failure = change(run, operator, machine, is_operated.then_some(Duration::ZERO)).await.err();
    match Observations::read(run, operator).await {
        Ok(observed) => {
            let status = observed.status(machine);
            let failure = failure.and_then(|failure| match (failure.is_awaited(), status.requires_action) {
                (true, true) => Some(DeploymentError::Unresolved("the change of this machine")),
                (true, false) if is_operated || status.waiting.is_some() => None,
                (true | false, _) => Some(failure),
            });
            Ok((status, failure))
        }
        Err(unread) => Err(match failure {
            Some(failure) => nev![failure, unread].into(),
            None => unread,
        }),
    }
}

async fn controllers(run: &Run, operator: &Operator<'_>) -> Result<Option<controller::Status>, DeploymentError> {
    OptionFuture::from(operator.document.state.as_ref().map(async |_| controller::status(run, operator.document, &operator.name(), operator.host).await)).await.transpose()
}

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    machine status: Read Status, "Show the state of each machine, what a step waits for and which data awaits a restore";
    machine drain: Change Drain, "Take a machine out of service and move what can move";
    machine return: Change Return, "Bring a machine back into service";
    machine fence: Replace Fence, "State that a machine is lost, so nothing of it can write again";
    machine replace: Replace Replace, "Show what a new server in the place of a lost one brings back, or order it";
}
