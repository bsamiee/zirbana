use core::fmt;
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, TryStreamExt, future::OptionFuture, stream};
use jiff::Timestamp;
use object_store::path::Path;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::time::sleep;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana_state::{Blob, Claim, Environment, Holder, Readers, Scope, StateFailure};

use crate::DeploymentError;
use crate::accounts::suppliers::unsupported_by;
use crate::host::{Host, Run};
use crate::operator::Operator;

// --- [MODULES] -------------------------------------------------------------------------

mod duties;
mod installation;
mod membership;
pub mod upkeep;
pub mod worker;

// --- [VALUES] --------------------------------------------------------------------------

const CONTROLLERS: &str = "controllers";
const HEARTBEATS: &str = "heartbeats";
const LEADERSHIP: &str = "leadership";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [STATUS]

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub environment: Name,
    pub leader: Option<Name>,
    pub machines: BTreeMap<Name, MachineStatus>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "state", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum MachineStatus {
    Moved,
    Enrolled {
        requested: Option<String>,
    },
    Reported {
        active: bool,
        version: String,
        requested: Option<String>,
        #[schemars(with = "String")]
        last_seen: Timestamp,
    },
}

impl fmt::Display for Status {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Controllers of {}", self.environment)?;
        self.machines.iter().try_for_each(|(machine, status)| match status {
            MachineStatus::Moved => writeln!(out, "  {machine} needs reinstallation at the new store"),
            MachineStatus::Enrolled { .. } => writeln!(out, "  {machine} enrolled, awaiting first report"),
            MachineStatus::Reported { active, version, requested, last_seen } => {
                let role = match (self.leader.as_ref() == Some(machine), active) {
                    (true, _) => "leader",
                    (false, true) => "standby",
                    (false, false) => "offline",
                };
                write!(out, "  {machine} {role}, engine {version}, last seen {last_seen}")?;
                requested.iter().filter(|next| *next != version).try_for_each(|next| write!(out, ", engine {next} requested"))?;
                writeln!(out)
            }
        })
    }
}

// --- [ENROLLMENT]

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub(crate) struct Enrollment {
    id: Uuid,
    pending: Option<Uuid>,
    machines: BTreeMap<Name, Member>,
    desired: Option<Update>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Member {
    id: Uuid,
    location: Uuid,
    asset: String,
    workspace: bool,
}

impl Member {
    fn heartbeat(&self, enrollment: &Environment) -> Path { enrollment.root.clone().join(HEARTBEATS).join(self.id.to_string()) }
}

#[derive(Debug, Serialize, Deserialize)]
struct Heartbeat {
    version: String,
    at: Timestamp,
    started: Timestamp,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Update {
    bundle: Bundle,
    blobs: BTreeMap<String, Blob>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Bundle {
    document: Value,
    engines: BTreeMap<String, Artifact>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Artifact {
    version: String,
    sha256: [u8; 32],
}

// --- [FLEET]

#[derive(Debug)]
struct Fleet {
    main: Environment,
    location: Option<Uuid>,
    enrollment: Environment,
}

impl Fleet {
    async fn new(main: Environment) -> Result<Self, StateFailure> {
        let location = main.location().await?;
        let enrollment = main.partition(CONTROLLERS);
        Ok(Self { main, location, enrollment })
    }

    async fn open(run: &Run, document: &Document, environment: &Name, host: &Host) -> Result<Self, DeploymentError> {
        require_shared_state(document, environment)?;
        let named = crate::definition::target::environment(document, environment)?;
        run.bounded(async || {
            let operator = Operator::connecting(run, document, Some(named), host);
            Ok(Self::new(operator.store().await?.environment(environment)).await?)
        })
        .await
    }

    fn leadership(&self) -> Environment { Environment { key: None, ..self.enrollment.partition(LEADERSHIP) } }

    async fn read(&self) -> Result<Enrollment, StateFailure> {
        let inspection = self.enrollment.inspect::<String, Enrollment>().await?;
        Ok(inspection.state.get(&String::new()).cloned().unwrap_or_default())
    }

    fn members<'roster>(&self, enrollment: &'roster Enrollment) -> impl Iterator<Item = (&'roster Name, &'roster Member)> {
        enrollment.machines.iter().filter(move |(_, member)| self.location == Some(member.location))
    }

    fn member<'roster>(&self, enrollment: &'roster Enrollment, machine: &Name) -> Option<&'roster Member> { enrollment.machines.get(machine).filter(|member| self.location == Some(member.location)) }

    fn session(&self, enrollment: &Enrollment) -> Option<Uuid> { self.members(enrollment).next().map(|_| enrollment.id) }

    async fn change(&self, run: &Run, host: &Host, change: impl AsyncFnOnce(&Claim<String, Enrollment>, Enrollment) -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
        let claim = self.enrollment.claim_until::<String, Enrollment>(Scope::everything(), &host.claimant("manage controllers"), run.interrupted()).await?;
        let enrollment = claim.found().get(&String::new()).cloned().unwrap_or_default();
        let changing = async {
            change(&claim, enrollment).await?;
            self.prune(&claim).await
        };
        DeploymentError::cleaned(changing.await, claim.release().await.map_err(DeploymentError::from))
    }

    async fn prune(&self, claim: &Claim<String, Enrollment>) -> Result<(), DeploymentError> {
        let enrollment = claim.state().get(&String::new()).cloned().unwrap_or_default();
        let blobs = enrollment.desired.iter().flat_map(|update| update.blobs.values().cloned()).collect::<BTreeSet<_>>();
        claim.retain(&blobs).await?;
        let Environment { store, root, .. } = &self.enrollment;
        let current = enrollment.machines.values().map(|member| member.heartbeat(&self.enrollment)).collect::<BTreeSet<_>>();
        let heartbeats = store.list(&root.clone().join(HEARTBEATS)).await.map_err(StateFailure::from)?;
        for obsolete in heartbeats.iter().filter(|key| !current.contains(*key)) {
            store.remove(obsolete).await.map_err(StateFailure::from)?;
        }
        Ok(())
    }

    async fn status(&self, run: &Run, environment: &Name) -> Result<Status, DeploymentError> {
        let leadership = self.leadership();
        let (enrollment, leadership) = tokio::join!(self.read(), leadership.inspect::<String, ()>());
        let (enrollment, leaders) = (enrollment?, leadership?.claims);
        let observing = stream::iter(enrollment.machines.keys()).map(async |machine| {
            let Some(member) = self.member(&enrollment, machine) else { return Ok((machine, false, MachineStatus::Moved)) };
            let requested = enrollment.desired.as_ref().and_then(|update| update.bundle.engines.get(&member.asset)).map(|engine| engine.version.clone());
            let report = self.enrollment.store.read(&member.heartbeat(&self.enrollment)).await.map_err(StateFailure::from)?;
            let Some(report) = report else { return Ok((machine, false, MachineStatus::Enrolled { requested })) };
            let Heartbeat { version, at, started } = zirbana::decoding::read(&report.bytes)?;
            let active = Timestamp::now().duration_since(at).unsigned_abs() <= self.main.lease;
            let leads = active && leaders.iter().any(|(holder, _)| holder.command == machine.as_ref() && holder.started == started);
            Ok::<_, DeploymentError>((machine, leads, MachineStatus::Reported { active, version, requested, last_seen: at }))
        });
        let observed = observing.buffer_unordered(run.parallel.get()).try_collect::<Vec<_>>().await?;
        let leader = observed.iter().find(|(_, leads, _)| *leads).map(|&(machine, ..)| machine.clone());
        let machines = observed.into_iter().map(|(machine, _, status)| (machine.clone(), status)).collect();
        Ok(Status { environment: environment.clone(), leader, machines })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn require_shared_state(document: &Document, environment: &Name) -> Result<(), DeploymentError> {
    document.state.is_some().ok_or_else(|| unsupported_by(environment, "controllers need a shared state store"))
}

pub(crate) async fn installed(main: &Environment) -> Result<bool, StateFailure> {
    let fleet = Fleet::new(main.clone()).await?;
    Ok(fleet.session(&fleet.read().await?).is_some())
}

pub(crate) async fn enrolled(main: &Environment, machine: &Name) -> Result<bool, StateFailure> {
    let fleet = Fleet::new(main.clone()).await?;
    Ok(fleet.member(&fleet.read().await?, machine).is_some())
}

pub(crate) async fn has_enrollment(main: &Environment) -> Result<bool, StateFailure> { Ok(!main.partition(CONTROLLERS).inspect::<String, Enrollment>().await?.state.is_empty()) }

pub(crate) async fn observe_enrollment(
    main: &Environment,
    holder: &Holder,
    write: impl AsyncFnOnce(Option<Uuid>, &Claim<String, Enrollment>) -> Result<(), DeploymentError>,
) -> Result<(), DeploymentError> {
    let fleet = Fleet::new(main.clone()).await?;
    let reader = fleet.enrollment.claim_until::<String, Enrollment>(Scope::default().reading([""]), holder, sleep(main.lease)).await?;
    let active = reader.found().get(&String::new()).and_then(|enrollment| fleet.session(enrollment));
    DeploymentError::cleaned(write(active, &reader).await, reader.release().await.map_err(DeploymentError::from))
}

pub(crate) async fn share(environment: &Environment, readers: &Readers, holder: &Holder) -> Result<(), StateFailure> {
    let controllers = environment.partition(CONTROLLERS);
    let shared = controllers.is_initialized().await?.then(|| controllers.share::<String, Enrollment>(readers, holder));
    OptionFuture::from(shared).await.transpose().map(drop)
}

pub(crate) async fn transfer(from: &Environment, to: &Environment, holder: &Holder) -> Result<(), StateFailure> {
    let (from, to) = (from.partition(CONTROLLERS), to.partition(CONTROLLERS));
    let moved = from.is_initialized().await?.then(|| from.transfer::<String, Enrollment>(&to, holder));
    OptionFuture::from(moved).await.transpose().map(drop)
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use installation::service_id;
pub use installation::{install, remove, status, update};
pub use membership::{Exit, serve};

pub use crate::requests::controller::Install;
