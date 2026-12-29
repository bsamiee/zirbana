use core::fmt;
use core::time::Duration;
use std::collections::BTreeMap;
use std::io;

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
use zirbana_state::store::write_confirmed;
use zirbana_state::{Claim, Environment, Holder, Readers, Scope, StateFailure};

use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::{DeploymentError, suppliers::unsupported_by};

// --- [MODULES] -------------------------------------------------------------------------

mod installation;
mod runtime;

// --- [VALUES] --------------------------------------------------------------------------

const CONTROLLERS: &str = "controllers";
const ARTIFACTS: &str = "artifacts";
const HEARTBEATS: &str = "heartbeats";
const PUBLICATION: &str = "publication";
const LEADERSHIP: &str = "leadership";
const ENROLLMENT: &str = "enrollment";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub environment: Name,
    pub desired_version: Option<String>,
    pub leader: Option<Name>,
    pub machines: BTreeMap<Name, MachineStatus>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MachineStatus {
    pub installed: bool,
    pub version: Option<String>,
    pub desired_version: Option<String>,
    pub active: bool,
    #[schemars(with = "Option<String>")]
    pub last_seen: Option<Timestamp>,
}

impl fmt::Display for Status {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Controllers of {}", self.environment)?;
        self.desired_version.iter().try_for_each(|version| writeln!(out, "  Requested engine {version}"))?;
        self.machines.iter().try_for_each(|(machine, status)| {
            let role = match (self.leader.as_ref() == Some(machine), status.active) {
                (true, _) => "leader",
                (false, true) => "standby",
                (false, false) => "offline",
            };
            match (&status.version, status.last_seen) {
                _ if !status.installed => writeln!(out, "  {machine} needs reinstallation at the new store"),
                (Some(version), Some(seen)) => writeln!(out, "  {machine} {role}, engine {version}, last seen {seen}"),
                _ => writeln!(out, "  {machine} enrolled, awaiting first report"),
            }
        })
    }
}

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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Update {
    version: String,
    document: Value,
    releases: BTreeMap<String, Artifact>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Artifact {
    version: String,
    sha256: [u8; 32],
}

impl Artifact {
    fn key(&self, environment: &Environment) -> Path { environment.root.clone().join(ARTIFACTS).join(hex::encode(self.sha256)) }

    async fn place(&self, environment: &Environment, path: &std::path::Path) -> Result<(), DeploymentError> {
        let key = self.key(environment);
        let stored = environment.store.read(&key).await.map_err(StateFailure::from)?.ok_or_else(|| StateFailure::conflict(&key, "holds no controller engine artifact"))?;
        let (expected, path) = (self.sha256, path.to_owned());
        tokio::task::spawn_blocking(move || {
            let bytes = stored.bytes.as_ref();
            (zirbana_filesystem::digest(bytes)? == expected).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, format!("controller engine `{key}` differs from its checksum")))?;
            zirbana_filesystem::replacement::create(&path, 0o755, bytes)
        })
        .await
        .map_err(io::Error::from)?
        .map_err(Into::into)
    }
}

#[derive(Debug)]
struct Fleet {
    main: Environment,
    location: Option<Uuid>,
    enrollment: Environment,
    leadership: Environment,
}

impl Fleet {
    // --- [ENROLLMENT]

    async fn new(main: Environment) -> Result<Self, StateFailure> {
        let location = main.location().await?;
        let enrollment = main.partition(CONTROLLERS);
        let leadership = Environment { key: None, ..enrollment.partition(LEADERSHIP) };
        Ok(Self { main, location, enrollment, leadership })
    }

    async fn open(run: &Run, document: &Document, environment: &Name, host: &Host) -> Result<Self, DeploymentError> {
        shared(document, environment)?;
        let named = crate::plan::environment(document, environment)?;
        run.bounded(async || {
            let operator = Operator::connecting(run, document, Some(named), host);
            Ok(Self::new(operator.store().await?.environment(environment)).await?)
        })
        .await
    }

    async fn read(&self) -> Result<Enrollment, StateFailure> {
        let inspected = self.enrollment.inspect::<String, Enrollment>().await?;
        Ok(inspected.state.get(&ENROLLMENT.to_owned()).cloned().unwrap_or_default())
    }

    fn installed(&self, member: &Member) -> bool { self.location == Some(member.location) }

    fn session(&self, enrollment: &Enrollment) -> Option<Uuid> { enrollment.machines.values().any(|member| self.installed(member)).then_some(enrollment.id) }

    async fn change(&self, run: &Run, host: &Host, change: impl AsyncFnOnce(&Claim<String, Enrollment>, String, Enrollment) -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
        let key = ENROLLMENT.to_owned();
        let holder = host.claimant(CONTROLLERS);
        let held = run
            .bounded(async || {
                loop {
                    match self.enrollment.claim::<String, Enrollment>(Scope::write([&key]), &holder).await {
                        Err(StateFailure::Held { .. }) => sleep(Duration::from_millis(250)).await,
                        answer => break answer.map_err(DeploymentError::from),
                    }
                }
            })
            .await?;
        let roster = held.found().get(&key).cloned().unwrap_or_default();
        let changed = change(&held, key, roster).await;
        DeploymentError::cleaned(changed, held.release().await.map_err(DeploymentError::from))
    }

    // --- [STATUS]

    async fn status(&self, run: &Run, environment: &Name) -> Result<Status, DeploymentError> {
        let (enrollment, leadership) = tokio::join!(self.read(), self.leadership.inspect::<String, ()>());
        let (enrollment, leadership) = (enrollment?, leadership?);
        let desired = self.session(&enrollment).and(enrollment.desired);
        let reports = stream::iter(enrollment.machines).map(async |(machine, member)| {
            let installed = self.installed(&member);
            let reading = installed.then(async || self.enrollment.store.read(&member.heartbeat(&self.enrollment)).await);
            let heartbeat = OptionFuture::from(reading).await.transpose().map_err(StateFailure::from)?.flatten();
            let observed = heartbeat.map(|stored| zirbana::decoding::read::<Heartbeat>(&stored.bytes)).transpose()?;
            let last_seen = observed.as_ref().map(|beat| beat.at);
            let active = last_seen.is_some_and(|at| Timestamp::now().duration_since(at).unsigned_abs() <= self.leadership.lease);
            let leader = active && leadership.claims.iter().any(|(holder, _)| holder.command == machine.as_ref() && observed.as_ref().is_some_and(|beat| beat.started == holder.started));
            let version = observed.map(|beat| beat.version);
            let requested = desired.as_ref().filter(|_| installed).and_then(|update| update.releases.get(&member.asset));
            let desired_version = requested.map(|artifact| artifact.version.clone());
            Ok::<_, DeploymentError>((machine, MachineStatus { installed, version, desired_version, active, last_seen }, leader))
        });
        let observed = reports.buffer_unordered(run.parallel.get()).try_collect::<Vec<_>>().await?;
        let leader = observed.iter().find(|(_, _, leader)| *leader).map(|(machine, ..)| machine.clone());
        let machines = observed.into_iter().map(|(machine, status, _)| (machine, status)).collect();
        Ok(Status { environment: environment.clone(), desired_version: desired.map(|update| update.version), leader, machines })
    }

    // --- [RETENTION]

    async fn prune(&self, publisher: &Claim<String, ()>) -> Result<(), DeploymentError> {
        let store = &self.enrollment.store;
        let artifacts = self.enrollment.root.clone().join(ARTIFACTS);
        let beats = self.enrollment.root.clone().join(HEARTBEATS);
        let (listed, reports) = tokio::join!(store.list(&artifacts), store.list(&beats));
        let (listed, reports) = (listed.map_err(StateFailure::from)?, reports.map_err(StateFailure::from)?);
        let current = self.read().await?;
        let binaries = current.desired.iter().flat_map(|update| update.releases.values()).map(|artifact| artifact.key(&self.enrollment));
        let wanted = binaries.chain(current.machines.values().map(|member| member.heartbeat(&self.enrollment))).collect::<std::collections::BTreeSet<_>>();
        for obsolete in listed.into_iter().chain(reports).filter(|listed| !wanted.contains(listed)) {
            publisher.require_current().await?;
            store.remove(&obsolete).await.map_err(StateFailure::from)?;
        }
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn shared(document: &Document, environment: &Name) -> Result<(), DeploymentError> { document.state.is_some().ok_or_else(|| unsupported_by(environment, "controllers need a shared state store")) }

pub(crate) async fn installed(main: &Environment) -> Result<bool, StateFailure> {
    let fleet = Fleet::new(main.clone()).await?;
    Ok(fleet.session(&fleet.read().await?).is_some())
}

pub(crate) async fn enrolled(main: &Environment, machine: &Name) -> Result<bool, StateFailure> {
    let fleet = Fleet::new(main.clone()).await?;
    Ok(fleet.read().await?.machines.get(machine).is_some_and(|member| fleet.installed(member)))
}

pub(crate) async fn has_enrollment(main: &Environment) -> Result<bool, StateFailure> { Ok(!main.partition(CONTROLLERS).inspect::<String, Enrollment>().await?.state.is_empty()) }

pub(crate) async fn observe_enrollment(
    main: &Environment,
    holder: &Holder,
    write: impl AsyncFnOnce(Option<Uuid>, &Claim<String, Enrollment>) -> Result<(), DeploymentError>,
) -> Result<(), DeploymentError> {
    let fleet = Fleet::new(main.clone()).await?;
    let key = ENROLLMENT.to_owned();
    let reader = fleet.enrollment.claim::<String, Enrollment>(Scope::default().reading([&key]), holder).await?;
    let active = reader.found().get(&key).and_then(|roster| fleet.session(roster));
    DeploymentError::cleaned(write(active, &reader).await, reader.release().await.map_err(DeploymentError::from))
}

pub(crate) async fn share(environment: &Environment, readers: &Readers, holder: &Holder) -> Result<(), StateFailure> {
    let controllers = environment.partition(CONTROLLERS);
    let shared = controllers.is_initialized().await?.then(|| controllers.share::<String, Enrollment>(readers, holder));
    OptionFuture::from(shared).await.transpose().map(drop)
}

pub(crate) async fn transfer(from: &Environment, to: &Environment, holder: &Holder) -> Result<(), StateFailure> {
    let (from, to) = (from.partition(CONTROLLERS), to.partition(CONTROLLERS));
    let moving = from.is_initialized().await?.then(async || {
        let publisher = Environment { key: None, ..from.partition(PUBLICATION) };
        let claim = publisher.claim::<String, ()>(Scope::everything(), holder).await?;
        let transfer = async {
            from.transfer::<String, Enrollment>(&to, holder).await?;
            let artifacts = from.store.list(&from.root.clone().join(ARTIFACTS)).await?;
            for source in artifacts {
                claim.require_current().await?;
                let name = source.filename().ok_or_else(|| StateFailure::conflict(&source, "has no engine identity"))?;
                let destination = to.root.clone().join(ARTIFACTS).join(name);
                let stored = from.store.read(&source).await?.ok_or_else(|| StateFailure::conflict(&source, "lost the controller engine during the move"))?;
                write_confirmed(&*to.store, &destination, None, &stored.bytes).await?.ok_or_else(|| StateFailure::conflict(&destination, "holds a different engine"))?;
                from.store.remove(&source).await?;
            }
            for beat in from.store.list(&from.root.clone().join(HEARTBEATS)).await? {
                claim.require_current().await?;
                from.store.remove(&beat).await?;
            }
            Ok::<_, StateFailure>(())
        };
        let moved = transfer.await;
        moved.and(claim.release().await)
    });
    OptionFuture::from(moving).await.transpose().map(drop)
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use installation::service_id;
pub use installation::{install, remove, status, update};
pub use runtime::{Exit, serve};

pub use crate::requests::controller::Install;
