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
use super::renames::conflict;
use super::work::{Infrastructure, Rewrite};
use crate::DeploymentError;

// --- [VALUES] --------------------------------------------------------------------------

const CONTROLLERS: &str = "controllers";
const HEARTBEATS: &str = "heartbeats";
const LEADERSHIP: &str = "leadership";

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
    pub obstacle: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Settings {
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

impl Member {
    pub(crate) fn server(&self, machine: &Id<{ Kind::Machine }>, state: &Snapshot) -> Server {
        match (state.in_transition(machine.name()), state.hosts.get(machine)) {
            (Some(availability), _) if !availability.accepts_work() => Server::Unavailable,
            (_, None) => Server::Gone,
            (_, Some(host_key)) if *host_key != self.host_key => Server::Replaced,
            (_, Some(_)) => Server::Current,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Update {
    pub bundle: Bundle,
    pub blobs: BTreeMap<String, Blob>,
}

impl Update {
    pub(crate) fn version(&self, member: &Member) -> Option<&str> { self.bundle.version(&member.asset).filter(|_| member.obstacle.is_none()) }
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
    pub version: String,
    pub bundle: Fingerprint,
    pub role: Role,
    pub trial: Option<Trial>,
    pub observations: Observations<Address>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub(crate) enum Role {
    #[default]
    Standby,
    Leader {
        failures: BTreeMap<Duty, Failure>,
        unmet: BTreeMap<Address, UnmetDemand>,
    },
}

#[derive(Debug, Clone)]
pub(crate) enum Received {
    Read(StoreTime, Box<Heartbeat>),
    Unread,
}

#[derive(Debug)]
pub(crate) struct Roster {
    pub at: StoreTime,
    pub lease: Duration,
    pub members: BTreeMap<Id<{ Kind::Machine }>, (Member, Option<Received>)>,
}

impl Roster {
    pub(crate) fn is_recent(&self, StoreTime(at): StoreTime) -> bool { self.at.0.duration_since(at).unsigned_abs() <= self.lease }

    pub(crate) fn heartbeats(&self) -> impl Iterator<Item = (&Id<{ Kind::Machine }>, &Member, StoreTime, &Heartbeat)> {
        self.members.iter().filter_map(|(machine, (member, received))| match received.as_ref()? {
            Received::Read(at, heartbeat) => Some((machine, member, *at, &**heartbeat)),
            Received::Unread => None,
        })
    }

    pub(crate) fn leader(&self) -> Option<(&Id<{ Kind::Machine }>, &BTreeMap<Address, UnmetDemand>)> {
        let leaders = self.heartbeats().filter(|(_, _, at, _)| self.is_recent(*at)).filter_map(|(machine, _, at, heartbeat)| match &heartbeat.role {
            Role::Leader { unmet, .. } => Some((at, machine, unmet)),
            Role::Standby => None,
        });
        leaders.max_by_key(|(at, ..)| *at).map(|(_, machine, unmet)| (machine, unmet))
    }

    pub(crate) fn silent(&self, state: &Snapshot) -> impl Iterator<Item = (&Id<{ Kind::Machine }>, Timestamp)> {
        self.members.iter().filter(|(machine, (member, _))| matches!(member.server(machine, state), Server::Current | Server::Replaced)).filter_map(|(machine, (member, received))| {
            let last = match received {
                None => StoreTime(member.since),
                Some(Received::Read(at, _)) => *at,
                Some(Received::Unread) => return None,
            };
            (!self.is_recent(last)).then_some((machine, last.0))
        })
    }
}

// --- [DUTIES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema, strum::VariantArray, derive_more::Display)]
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Failure {
    #[schemars(with = "String")]
    pub since: Timestamp,
    pub reason: String,
}

// --- [DEMAND]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(deny_unknown_fields)]
#[display("since {since}, {copies}")]
pub struct UnmetDemand {
    #[schemars(with = "String")]
    pub since: Timestamp,
    pub copies: Unmet,
}

// --- [UPDATES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Trial {
    pub bundle: Fingerprint,
    pub version: String,
    pub since: Timestamp,
    pub refusal: Option<String>,
}

impl Trial {
    pub(crate) const fn is_underway(&self) -> bool { self.refusal.is_none() }

    pub(crate) fn resumed(self) -> Self { Self { refusal: self.refusal.or_else(|| Some("the controller ended while it tried this engine".to_owned())), ..self } }
}

// --- [FLEET]

#[derive(Debug)]
pub(crate) struct Fleet {
    pub main: Partition,
    pub enrollment: Partition,
    pub location: Option<Uuid>,
}

impl Fleet {
    pub(crate) async fn open(main: Partition) -> Result<Self, StateFailure> {
        let (location, enrollment) = (main.location().await?, main.child(CONTROLLERS));
        Ok(Self { main, enrollment, location })
    }

    pub(crate) fn leadership(&self) -> Partition { leadership(&self.main) }

    // --- [MEMBERS]

    pub(crate) async fn read(&self) -> Result<Enrollment, StateFailure> { Ok(self.enrollment.inspect::<String, Enrollment>().await?.state.get(&String::new()).cloned().unwrap_or_default()) }

    pub(crate) fn members<'fleet>(&self, enrollment: &'fleet Enrollment) -> impl Iterator<Item = (&'fleet Id<{ Kind::Machine }>, &'fleet Member)> + use<'fleet> {
        let location = self.location;
        enrollment.machines.iter().filter(move |(_, member)| location == Some(member.location))
    }

    pub(crate) fn member<'fleet>(&self, enrollment: &'fleet Enrollment, machine: &Id<{ Kind::Machine }>) -> Option<&'fleet Member> {
        enrollment.machines.get(machine).filter(|member| self.location == Some(member.location))
    }

    pub(crate) fn session(&self, enrollment: &Enrollment) -> Option<Session> { self.members(enrollment).next().map(|_| Session { id: enrollment.session, lease: self.main.lease }) }

    // --- [HEARTBEATS]

    pub(crate) fn heartbeat(&self, member: Uuid) -> Document<Heartbeat> { self.enrollment.child(HEARTBEATS).document(&member.to_string()) }

    pub(crate) fn trial_heartbeat(&self, member: Uuid) -> Document<Heartbeat> { self.enrollment.child(HEARTBEATS).document(&format!("{member}.trial")) }

    pub(crate) async fn roster(&self, enrollment: &Enrollment) -> Result<Roster, StateFailure> {
        let reading = self.members(enrollment).map(async |(machine, member)| {
            let received = match self.heartbeat(member.id).read_dated().await {
                Err(StateFailure::Unread { .. }) => Some(Received::Unread),
                heartbeat => heartbeat?.map(|(at, heartbeat)| Received::Read(StoreTime(at), Box::new(heartbeat))),
            };
            Ok::<_, StateFailure>((machine.clone(), (member.clone(), received)))
        });
        let (members, at) = tokio::join!(join_all(reading), self.main.time());
        Ok(Roster { at: StoreTime(at?), lease: self.main.lease, members: members.into_iter().collect::<Result<_, _>>()? })
    }

    pub(crate) async fn unmet(&self) -> Result<BTreeMap<Address, UnmetDemand>, StateFailure> {
        let roster = self.roster(&self.read().await?).await?;
        Ok(roster.leader().map_or_default(|(_, unmet)| unmet.clone()))
    }

    // --- [CLAIMS]

    pub(crate) async fn prune(&self, claim: &Claim<String, Enrollment>) -> Result<(), StateFailure> {
        let enrollment = claim.state().get(&String::new()).cloned().unwrap_or_default();
        claim.attachments(&String::new()).retain(&enrollment.desired.iter().flat_map(|update| update.blobs.values().cloned()).collect::<BTreeSet<_>>()).await?;
        let heartbeats = self.enrollment.child(HEARTBEATS);
        let members = enrollment.machines.values().map(|member| member.id.to_string()).collect::<BTreeSet<_>>();
        for obsolete in heartbeats.store.list(&heartbeats.root).await?.iter().filter(|path| path.filename().is_some_and(|member| !members.contains(member))) {
            heartbeats.store.remove(obsolete).await?;
        }
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn installed(main: &Partition) -> Result<bool, StateFailure> {
    let fleet = Fleet::open(main.clone()).await?;
    Ok(fleet.session(&fleet.read().await?).is_some())
}

// --- [RENAMES]

pub(super) async fn moves(main: &Partition, renames: &Renames) -> Result<BTreeMap<Address, Address>, StateFailure> {
    let enrollment = main.child(CONTROLLERS).inspect::<String, Enrollment>().await?.state.get(&String::new()).cloned();
    renames.apply(|renaming| drop(Rewrite::<Infrastructure>::rewritten(enrollment, renaming))).map(|((), moves)| moves).map_err(conflict)
}

pub(super) async fn rename(main: &Partition, renames: &Renames, holder: &Holder) -> Result<(), StateFailure> {
    let enrollments = main.child(CONTROLLERS);
    if !enrollments.is_initialized().await? {
        return Ok(());
    }
    let claim = enrollments.claim_until::<String, Enrollment>(Scope::everything(), holder, sleep(main.lease)).await?;
    let renaming = async {
        let enrollment = claim.found().get(&String::new()).cloned();
        let (renamed, _) = renames.apply(|renaming| Rewrite::<Infrastructure>::rewritten(enrollment, renaming)).map_err(conflict)?;
        claim.set(String::new(), renamed).await
    };
    renaming.await.and(claim.release().await)
}

// --- [QUESTIONS]

pub(crate) fn leadership(main: &Partition) -> Partition { main.child(CONTROLLERS).child(LEADERSHIP) }

pub(crate) async fn has_enrollment(main: &Partition) -> Result<bool, StateFailure> { Ok(!main.child(CONTROLLERS).inspect::<String, Enrollment>().await?.state.is_empty()) }

pub(crate) async fn observe_enrollment(
    main: &Partition,
    holder: &Holder,
    write: impl AsyncFnOnce(Option<Session>, &Claim<String, Enrollment>) -> Result<(), DeploymentError>,
) -> Result<(), DeploymentError> {
    let fleet = Fleet::open(main.clone()).await?;
    let reader = fleet.enrollment.claim_until::<String, Enrollment>(Scope::default().reading([""]), holder, sleep(main.lease)).await?;
    let session = reader.found().get(&String::new()).and_then(|enrollment| fleet.session(enrollment));
    DeploymentError::cleaned(write(session, &reader).await, reader.release().await.map_err(DeploymentError::from))
}
