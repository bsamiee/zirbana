use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use futures::future::join_all;
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::time::sleep;
use uuid::Uuid;
use zirbana::reference::{Address, Id, Kind, Renames, Rewrite};
use zirbana_monitoring::contact::{Observations, StoreTime};
use zirbana_placement::scheduling::Unmet;
use zirbana_service_manager::supervision::Limits;
use zirbana_state::records::Fingerprint;
use zirbana_state::{Blob, Claim, Document, Holder, Partition, Scope, StateFailure};

use super::Snapshot;
use super::availability::Availability;
use super::renames::conflict;
use super::work::{Infrastructure, Rewrite};
use crate::DeploymentError;
use crate::errors::failure::report;

// --- [VALUES] --------------------------------------------------------------------------

const CONTROLLERS: &str = "controllers";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ENROLLMENT]

#[derive(Debug, Default, Clone, Serialize, Deserialize, Rewrite)]
#[serde(deny_unknown_fields)]
pub(crate) struct Enrollment {
    pub session: Uuid,
    pub machines: BTreeMap<Id<{ Kind::Machine }>, Member>,
    pub desired: Option<Update>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Session {
    pub id: Uuid,
    pub lease: Duration,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Member {
    pub id: Uuid,
    pub location: Uuid,
    pub since: Timestamp,
    pub host_key: String,
    pub asset: String,
    pub settings: Settings,
}

impl Member {
    pub(crate) fn server(&self, machine: &Id<{ Kind::Machine }>, state: &Snapshot) -> Server {
        match (state.target(machine.name()).availability, state.hosts.get(machine)) {
            (Availability::Absent, _) | (Availability::Active, None) => Server::Gone,
            (Availability::Active, Some(host_key)) if *host_key != self.host_key => Server::Replaced,
            (Availability::Active, Some(_)) => Server::Current,
            (Availability::Ordered { .. } | Availability::Cordoned { .. } | Availability::Returning { .. } | Availability::Off { .. } | Availability::Lost { .. }, _) => Server::Unavailable,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub credentials: Option<PathBuf>,
    pub workspace: Option<PathBuf>,
    pub limits: Limits,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Server {
    Current,
    Replaced,
    Gone,
    Unavailable,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Update {
    pub fingerprint: Fingerprint,
    pub bundle: Bundle,
    pub blobs: BTreeMap<String, Blob>,
    pub sealed: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Bundle {
    pub document: Value,
    pub engines: BTreeMap<String, Artifact>,
}

impl Bundle {
    pub(crate) fn version(&self, asset: &str) -> Option<&str> { self.engines.get(asset).map(|engine| engine.version.as_str()) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Artifact {
    pub version: String,
    pub sha256: [u8; 32],
}

zirbana::Rewrite! { Infrastructure: Member, Update }

// --- [HEARTBEATS]

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Heartbeat {
    pub sequence: u64,
    pub engine: RunningEngine,
    pub leadership: Option<Leadership>,
    pub observations: Observations<Address>,
}

#[report(Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RunningEngine {
    pub version: String,
    pub bundle: Fingerprint,
    pub trial: Option<Trial>,
}

#[report(Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Trial {
    pub bundle: Fingerprint,
    pub version: String,
    #[schemars(with = "String")]
    pub since: Timestamp,
    pub refusal: Option<String>,
}

impl Trial {
    pub(crate) const fn is_underway(&self) -> bool { self.refusal.is_none() }

    pub(crate) fn resumed(self) -> Self { Self { refusal: self.refusal.or_else(|| Some("the controller ended while it tried this engine".to_owned())), ..self } }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Leadership {
    pub failures: BTreeMap<Duty, Failure>,
    pub unmet: BTreeMap<Address, UnmetDemand>,
}

#[report(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
#[schemars(rename = "ControllerRole")]
#[display(rename_all = "lowercase")]
pub enum Role {
    Standby,
    Leader,
    Offline,
}

#[derive(Debug)]
pub(crate) struct Roster {
    pub at: StoreTime,
    pub lease: Duration,
    pub members: BTreeMap<Id<{ Kind::Machine }>, (Member, Result<Option<(StoreTime, Heartbeat)>, StateFailure>)>,
}

impl Roster {
    pub(crate) fn is_recent(&self, StoreTime(at): StoreTime) -> bool { self.at.0.duration_since(at).unsigned_abs() <= self.lease }

    pub(crate) fn heartbeats(&self) -> impl Iterator<Item = (&Id<{ Kind::Machine }>, &Member, StoreTime, &Heartbeat)> {
        self.members.iter().filter_map(|(machine, (member, received))| {
            let (at, heartbeat) = received.as_ref().ok()?.as_ref()?;
            Some((machine, member, *at, heartbeat))
        })
    }

    pub(crate) fn leader(&self) -> Option<(&Id<{ Kind::Machine }>, &Leadership)> {
        let leaders = self.heartbeats().filter(|(_, _, at, _)| self.is_recent(*at)).filter_map(|(machine, _, at, heartbeat)| Some((at, machine, heartbeat.leadership.as_ref()?)));
        leaders.max_by_key(|(at, ..)| *at).map(|(_, machine, leadership)| (machine, leadership))
    }

    pub(crate) fn role(&self, machine: &Id<{ Kind::Machine }>, at: StoreTime) -> Role {
        match self.leader() {
            Some((leader, _)) if leader == machine => Role::Leader,
            _ if self.is_recent(at) => Role::Standby,
            _ => Role::Offline,
        }
    }

    pub(crate) fn silent(&self, state: &Snapshot) -> impl Iterator<Item = (&Id<{ Kind::Machine }>, Timestamp)> {
        self.members.iter().filter(|(machine, (member, _))| matches!(member.server(machine, state), Server::Current | Server::Replaced)).filter_map(|(machine, (member, received))| {
            let last = received.as_ref().ok()?.as_ref().map_or(StoreTime(member.since), |(at, _)| *at);
            (!self.is_recent(last)).then_some((machine, last.0))
        })
    }
}

// --- [DUTIES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema, strum::VariantArray, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
#[display(rename_all = "kebab-case")]
pub enum Duty {
    Runs,
    Restores,
    Rollouts,
    Machines,
    Clusters,
    Failovers,
    Entrances,
    Addresses,
    Grants,
    Controllers,
    Drift,
    Repair,
    Scaling,
    Commands,
    Queues,
    Backups,
    SanitizedArchives,
    Rehearsals,
    Partitions,
    Databases,
}

#[report(Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Failure {
    #[schemars(with = "String")]
    pub since: Timestamp,
    pub reason: String,
}

#[report(Clone, PartialEq, Eq, derive_more::Display)]
#[serde(deny_unknown_fields)]
#[display("since {since}, {copies}")]
pub struct UnmetDemand {
    #[schemars(with = "String")]
    pub since: Timestamp,
    pub copies: Unmet,
}

// --- [STORAGE]

#[derive(Debug)]
pub(crate) struct Fleet {
    pub main: Partition,
    pub enrollment: Partition,
    pub location: Option<Uuid>,
}

impl Fleet {
    const HEARTBEATS: &str = "heartbeats";

    pub(crate) async fn open(main: Partition) -> Result<Self, StateFailure> {
        let (location, enrollment) = (main.location().await?, main.child(CONTROLLERS));
        Ok(Self { main, enrollment, location })
    }

    pub(crate) async fn state(&self) -> Result<Snapshot, StateFailure> { Ok(Snapshot::from(&self.main.read::<Address, Snapshot>(&Scope::everything()).await?)) }
    pub(crate) async fn read(&self) -> Result<Enrollment, StateFailure> { Ok(enrolled(&self.main).await?.unwrap_or_default()) }
    pub(crate) fn session(&self, enrollment: &Enrollment) -> Option<Session> { self.members(enrollment).next().map(|_| Session { id: enrollment.session, lease: self.main.lease }) }
    pub(crate) fn heartbeat(&self, member: Uuid) -> Document<Heartbeat> { self.enrollment.child(Self::HEARTBEATS).document(&member.to_string()) }
    pub(crate) fn trial_heartbeat(&self, member: Uuid) -> Document<Heartbeat> { self.enrollment.child(Self::HEARTBEATS).document(&format!("{member}.trial")) }

    pub(crate) fn members<'fleet>(&self, enrollment: &'fleet Enrollment) -> impl Iterator<Item = (&'fleet Id<{ Kind::Machine }>, &'fleet Member)> + use<'fleet> {
        let location = self.location;
        enrollment.machines.iter().filter(move |(_, member)| location == Some(member.location))
    }

    pub(crate) fn member<'fleet>(&self, enrollment: &'fleet Enrollment, machine: &Id<{ Kind::Machine }>) -> Option<&'fleet Member> {
        enrollment.machines.get(machine).filter(|member| self.location == Some(member.location))
    }

    pub(crate) async fn roster(&self, enrollment: &Enrollment) -> Result<Roster, StateFailure> {
        let reading = self.members(enrollment).map(async |(machine, member)| {
            let received = match self.heartbeat(member.id).read_dated().await {
                Err(unread @ StateFailure::Unread { .. }) => Err(unread),
                heartbeat => Ok(heartbeat?.map(|(at, heartbeat)| (StoreTime(at), heartbeat))),
            };
            Ok::<_, StateFailure>((machine.clone(), (member.clone(), received)))
        });
        let (members, at) = tokio::join!(join_all(reading), self.main.time());
        Ok(Roster { at: StoreTime(at?), lease: self.main.lease, members: members.into_iter().collect::<Result<_, _>>()? })
    }

    pub(crate) async fn unmet(&self) -> Result<BTreeMap<Address, UnmetDemand>, StateFailure> {
        let roster = self.roster(&self.read().await?).await?;
        Ok(roster.leader().map_or_default(|(_, leadership)| leadership.unmet.clone()))
    }

    pub(crate) async fn prune(&self, claim: &Claim<String, Enrollment>) -> Result<(), StateFailure> {
        let enrollment = claim.state().get(&String::new()).cloned().unwrap_or_default();
        claim.retain_attached(&String::new(), &enrollment.desired.iter().flat_map(|update| update.blobs.values().cloned()).collect::<BTreeSet<_>>()).await?;
        let members = enrollment.machines.values().map(|member| member.id.to_string()).collect::<BTreeSet<_>>();
        for (_, obsolete) in self.enrollment.child(Self::HEARTBEATS).documents::<Heartbeat>().await?.iter().filter(|(member, _)| !members.contains(*member)) {
            obsolete.remove().await?;
        }
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ENROLLMENT]

pub(crate) async fn installed(main: &Partition) -> Result<bool, StateFailure> {
    let fleet = Fleet::open(main.clone()).await?;
    Ok(fleet.session(&fleet.read().await?).is_some())
}

pub(crate) fn leadership(main: &Partition) -> Partition {
    const LEADERSHIP: &str = "leadership";
    main.child(CONTROLLERS).child(LEADERSHIP)
}

pub(crate) async fn observe_enrollment(
    main: &Partition,
    holder: &Holder,
    write: impl AsyncFnOnce(Option<Session>, &Claim<String, Enrollment>) -> Result<(), DeploymentError>,
) -> Result<(), DeploymentError> {
    let fleet = Fleet::open(main.clone()).await?;
    let writing = fleet.enrollment.claim_until::<String, Enrollment>(Scope::default().reading([""]), holder, sleep(main.lease)).await?.during(async |reader| {
        let session = reader.found().get(&String::new()).and_then(|enrollment| fleet.session(enrollment));
        write(session, reader).await
    });
    writing.await
}

pub(crate) async fn enrolled(main: &Partition) -> Result<Option<Enrollment>, StateFailure> { Ok(main.child(CONTROLLERS).inspect::<String, Enrollment>().await?.state.get(&String::new()).cloned()) }

// --- [RENAMES]

pub(super) async fn moves(main: &Partition, renames: &Renames) -> Result<BTreeMap<Address, Address>, StateFailure> {
    let enrollment = enrolled(main).await?;
    renames.apply(|renaming| drop(Rewrite::<Infrastructure>::rewritten(enrollment, renaming))).map(|((), moves)| moves).map_err(conflict)
}

pub(super) async fn rename(main: &Partition, renames: &Renames, holder: &Holder) -> Result<(), StateFailure> {
    let enrollments = main.child(CONTROLLERS);
    if enrollments.location().await?.is_none() {
        return Ok(());
    }
    let renaming = enrollments.claim_until::<String, Enrollment>(Scope::everything(), holder, sleep(main.lease)).await?.during(async |claim| {
        let enrollment = claim.found().get(&String::new()).cloned();
        let (renamed, _) = renames.apply(|renaming| Rewrite::<Infrastructure>::rewritten(enrollment, renaming)).map_err(conflict)?;
        claim.set(String::new(), renamed).await
    });
    renaming.await
}
