use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use zirbana_kubernetes::nodes::Drain;
use zirbana_machine::Machine;

use crate::configuration::{Join, NodeName, Phase, Role, Token, TokenHash, Tokens};
use crate::members::{Activity, Data, Host};
use crate::membership::{Action, Quorum, Reason, Topology};
use crate::observation::{EtcdMember, Installation, Observation, Registration, Seat, Status};
use crate::release::Version;
use crate::snapshots::{Recovery, Stage, Storage};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Members<'cluster> {
    pub topology: &'cluster Topology,
    pub tokens: &'cluster Tokens,
    pub machines: &'cluster BTreeMap<NodeName, Machine>,
    pub fenced: &'cluster BTreeSet<NodeName> = const { &BTreeSet::new() },
    pub unadmitted: &'cluster BTreeSet<NodeName> = const { &BTreeSet::new() },
    pub recovery: Option<&'cluster Recovery> = None,
    pub policy: &'cluster Policy = const { &Policy { .. } },
}

impl Members<'_> {
    pub fn plan(&self, observation: &Observation) -> Result<Option<Action>, Reason> {
        let situation = Situation { members: *self, observation };
        let foreign = observation.named(|_, status| status.seat == Some(Seat::OtherCluster));
        let away = observation.named(|_, status| status.voter().is_some() && !status.votes());
        match (self.recovery, &observation.control_plane) {
            (Some(recovery @ Recovery { stage: Stage::Asked | Stage::Begun, .. }), _) => situation.halt(recovery).map(Some),
            (_, Err(failure)) => situation.awaken(failure.as_ref()).map(Some),
            (_, Ok(_)) if !foreign.is_empty() => Err(Reason::OtherCluster(foreign)),
            (_, Ok(_)) if situation.ready().count() < observation.quorum().needed() => Err(Reason::NoQuorum { away, failure: None }),
            (_, Ok(_)) => situation.advance(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Policy {
    pub answer: Duration = Duration::from_secs(20),
    pub start: Duration = Duration::from_mins(10),
    pub grace: Duration = Duration::from_secs(30),
    pub drain: Drain = Drain { .. },
    pub deletes: BTreeSet<Data> = BTreeSet::new(),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Progress {
    Unsettled,
    Outdated,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Turn {
    Repair,
    Enrollment,
    Dismissal,
    Member(Role, Progress),
    Removal,
}

struct Situation<'view> {
    members: Members<'view>,
    observation: &'view Observation,
}

impl<'view> Situation<'view> {
    fn hosts(&self) -> impl Iterator<Item = (&'view NodeName, &'view Host)> { self.observation.nodes.iter().filter_map(|(name, status)| Some((name, status.host()?))) }

    // --- [RECOVERY]

    fn halt(&self, recovery: &Recovery) -> Result<Action, Reason> {
        let Members { machines, fenced, .. } = self.members;
        let silent = self.observation.named(|name, status| status.is_unread() && machines.contains_key(name));
        silent.is_empty().ok_or(Reason::Unanswered(silent))?;
        let unproven = self.observation.nodes.iter().find(|(name, status)| status.declared.is_some() && status.host().is_none() && !fenced.contains(*name));
        unproven.map_or(Ok(()), |(name, _)| Err(Reason::Unfenced(name.clone())))?;
        let servers = self.observation.nodes.iter().filter(|(_, status)| status.declared == Some(Role::Server) && !status.is_unread() && status.host().is_none_or(|host| host.role == Role::Server));
        let holds = |name: &NodeName| recovery.snapshot.files.iter().any(|file| matches!(&file.storage, Storage::Server(holder) if holder == name));
        let (first, _) = servers.min_by_key(|(name, _)| !holds(name)).ok_or_else(|| Reason::Unanswered(self.observation.named(|_, status| status.declared == Some(Role::Server))))?;
        Ok(Action::Halt { first: first.clone(), recovery: recovery.clone() })
    }

    // --- [SILENT_CONTROL_PLANE]

    fn awaken(&self, failure: Option<&String>) -> Result<Action, Reason> {
        let databases = self.hosts().filter_map(|(name, host)| Some((name, host, host.database.as_ref().filter(|database| database.member.is_some())?))).collect::<Vec<_>>();
        let after_reset = databases.iter().any(|(.., database)| database.is_reset);
        let holders = databases.into_iter().filter(|(.., database)| database.is_reset == after_reset).collect::<Vec<_>>();
        let opening = holders.iter().filter_map(|(name, host, _)| self.open(name, host));
        let idle = holders.iter().filter(|(_, host, _)| host.activity == Activity::Stopped || host.has_expired()).map(|(name, host, _)| Ok(start(name, host, None)));
        let correcting = holders.iter().filter(|(name, host, _)| self.is_correctable(name, host)).map(|(name, ..)| Ok(install(name, Phase::Voting)));
        let step = opening.chain(idle).chain(correcting).min_by_key(Result::is_err);
        step.unwrap_or_else(|| {
            let holding = holders.iter().map(|(name, ..)| *name).collect::<BTreeSet<_>>();
            let away = holders.iter().flat_map(|(.., database)| &database.members).filter(|name| !holding.contains(name)).cloned().collect::<BTreeSet<_>>();
            let has_quorum = after_reset || holding.len() >= Quorum { voters: holding.len() + away.len() }.needed();
            let unanswered = self.observation.named(|name, status| status.is_unread() && (status.declared == Some(Role::Server) || self.members.machines.contains_key(name)));
            match (holding.is_empty(), unanswered.is_empty()) {
                (false, _) if has_quorum => Err(Reason::NotReady(holders.into_iter().map(|(name, host, _)| (name.clone(), host.failure.clone())).collect())),
                (false, _) => Err(Reason::NoQuorum { away, failure: failure.cloned() }),
                (true, false) => Err(Reason::Unanswered(unanswered)),
                (true, true) => self.found(),
            }
        })
    }

    fn found(&self) -> Result<Action, Reason> {
        let mut nodes = self.observation.nodes.iter();
        let founding = nodes.clone().find(|(_, status)| status.host().is_some_and(|host| host.phase == Phase::Founding));
        let founder = founding.or_else(|| nodes.find(|(_, status)| status.declared == Some(Role::Server)));
        let (name, status) = founder.filter(|_| !self.members.topology.cluster.is_founded).ok_or(Reason::Stateless)?;
        let is_declared = |host: &Host| status.declared == Some(host.role);
        match status.host() {
            Some(host) if host.phase == Phase::Founding && host.activity != Activity::Stopped && host.failure.is_none() && (!is_declared(host) || self.is_current(name, host)) =>
                Err(not_ready(name, host)),
            Some(host) if !is_declared(host) => Ok(Action::Remove(name.clone())),
            Some(_) | None => Ok(install(name, Phase::Founding)),
        }
    }

    fn is_correctable(&self, name: &NodeName, host: &Host) -> bool {
        let Members { topology, tokens, .. } = self.members;
        let is_supported = host.release().is_some_and(|version| is_same_minor(version, topology.release.version) && version <= topology.release.version);
        is_supported && host.failure.is_some() && topology.role(name) == Some(Role::Server) && host.opens_with(&tokens.declared) && !self.is_current(name, host)
    }

    // --- [TURNS]

    fn advance(&self) -> Result<Option<Action>, Reason> {
        let turns = self.observation.nodes.iter().filter_map(|(name, status)| self.turn(name, status));
        let steps = self.rotation().map(|step| (Turn::Repair, step)).into_iter().chain(turns).sorted_by_key(|(turn, step)| (*turn, step.is_err()));
        let leading = steps.dedup_by(|(former, _), (turn, _)| former == turn || !matches!(turn, Turn::Member(Role::Agent, Progress::Unsettled) | Turn::Removal));
        leading.map(|(_, step)| step).min_by_key(Result::is_err).transpose()
    }

    fn turn(&self, name: &NodeName, status: &Status) -> Option<(Turn, Result<Action, Reason>)> {
        let Status { declared, installation, seat, registration } = status;
        let is_as_declared = |registration: &Registration| registration.is_ready() && registration.release() == Some(self.members.topology.release.version);
        let (turn, step) = match (*declared, seat, installation) {
            (Some(Role::Server), Some(Seat::Learner(member)), Installation::K3s(host)) if host.activity == Activity::Stopped && host.holds(&member.name) => (Turn::Repair, Ok(start(name, host, None))),
            (role, Some(Seat::Learner(member)), _) if role == Some(Role::Server) || member.name.is_empty() => (Turn::Repair, Err(Reason::Joining(name.clone()))),
            (Some(Role::Server), Some(Seat::Voter { .. }), Installation::Unknown) => (Turn::Member(Role::Server, Progress::Outdated), Err(unanswered(name))),
            (Some(Role::Server), Some(Seat::Voter { member, .. }), Installation::K3s(host)) if host.holds(&member.name) => self.settle(name, status, host)?,
            (_, Some(Seat::Learner(member)), _) | (Some(Role::Server), Some(Seat::Voter { member, .. }), _) => (Turn::Repair, Ok(expel(name, member))),
            (_, Some(Seat::Voter { .. }), _) => (Turn::Dismissal, self.leave(name, status)?),
            (None, ..) => (Turn::Removal, self.leave(name, status)?),
            (Some(Role::Server), _, Installation::Unknown) => (Turn::Enrollment, Err(unanswered(name))),
            (Some(Role::Agent), _, Installation::Unknown) if registration.as_ref().is_some_and(is_as_declared) => return None,
            (Some(Role::Agent), _, Installation::Unknown) => (Turn::Member(Role::Agent, Progress::Outdated), Err(unanswered(name))),
            (Some(Role::Agent), _, Installation::K3s(host)) if host.role == Role::Agent && registration.is_some() => self.settle(name, status, host)?,
            (Some(role), ..) => {
                let is_former = status.host().map_or(registration.is_some(), |host| host.role != role);
                let step = if is_former { self.leave(name, status)? } else { self.join(name, status) };
                (if role == Role::Server { Turn::Enrollment } else { Turn::Member(role, Progress::Unsettled) }, step)
            }
        };
        let is_away = status.voter().is_some() && (!status.votes() || status.host().is_some_and(|host| host.activity != Activity::Running));
        Some((if is_away { Turn::Repair } else { turn }, step))
    }

    // --- [MEMBERS]

    fn join(&self, name: &NodeName, status: &Status) -> Result<Action, Reason> {
        let is_beside = |other: &NodeName, beside: &Status| other == name || [status.declared, beside.declared] == [Some(Role::Server); 2] && beside.seat.is_none();
        let is_joining = |name: &NodeName, host: &Host| host.activity == Activity::Changing && host.failure.is_none() && host.database.is_none() && self.is_led(host) && self.is_current(name, host);
        let mut beside = self.observation.nodes.iter().filter(|(other, beside)| is_beside(other, beside)).filter_map(|(other, beside)| Some((other, beside.host()?)));
        let joining = beside.find(|(name, host)| is_joining(name, host));
        joining.map_or(Ok(()), |(name, host)| Err(not_ready(name, host)))?;
        (!self.members.unadmitted.contains(name)).ok_or_else(|| Reason::Unadmitted(name.clone()))?;
        self.supports(status)?;
        self.lead(name)
    }

    fn settle(&self, name: &NodeName, status: &Status, host: &Host) -> Option<(Turn, Result<Action, Reason>)> {
        let registration = status.registration.as_ref();
        let is_voting = status.voter().is_none() || status.votes();
        let is_replicated = host.key().is_none_or(|key| Some(key) == self.key());
        let is_ready = host.activity == Activity::Running && registration.is_some_and(Registration::is_ready) && is_voting && is_replicated;
        let is_led = host.role == Role::Server || self.is_led(host);
        let change = match host.role {
            _ if is_led && self.is_current(name, host) || !host.opens_with(&self.members.tokens.declared) =>
                host.expiration.filter(|_| is_ready || host.has_expired()).map(|_| Ok(start(name, host, None))),
            Role::Server => Some(Ok(install(name, Phase::Voting))),
            Role::Agent => Some(self.lead(name)),
        };
        let replaces_kubelet = host.release().is_some_and(|version| !is_same_minor(version, self.members.topology.release.version));
        let has_pods = registration.is_some_and(|registration| !registration.is_drained()) && (is_ready || is_led && !host.has_expired());
        let must_drain = replaces_kubelet && host.failure.is_none() && has_pods;
        let permitted = |step| {
            let permission = self.supports(status).and_then(|()| self.observation.absence(name));
            (if is_ready { Progress::Outdated } else { Progress::Unsettled }, permission.and(step))
        };
        let (progress, step) = match (self.open(name, host), change, host.activity) {
            (Some(Err(_)), ..) => (Progress::Unsettled, self.leave(name, status)?),
            (Some(opening), ..) => (Progress::Unsettled, opening),
            (None, Some(change), _) if !must_drain => permitted(change),
            (None, Some(_), _) if is_ready => permitted(Ok(Action::Drain(name.clone()))),
            (None, _, Activity::Stopped) => (Progress::Unsettled, Ok(start(name, host, None))),
            (None, ..) if !is_ready => (Progress::Unsettled, Err(not_ready(name, host))),
            (None, ..) => registration.filter(|registration| registration.is_withdrawn()).map(|_| (Progress::Unsettled, Ok(Action::Readmit(name.clone()))))?,
        };
        Some((Turn::Member(host.role, progress), step))
    }

    fn leave(&self, name: &NodeName, status: &Status) -> Option<Result<Action, Reason>> {
        let Status { installation, registration, .. } = status;
        let is_running = match installation {
            Installation::K3s(host) => host.activity == Activity::Running,
            Installation::Unknown => status.votes(),
            Installation::None(_) => false,
        };
        let left = Quorum { voters: self.observation.quorum().voters.saturating_sub(1) };
        match (self.observation.permit(name, left), status.voter(), installation, registration) {
            (Err(reason), ..) => Some(Err(reason)),
            (Ok(_), .., Some(registration)) if is_running && registration.is_ready() && !registration.is_drained() => Some(Ok(Action::Drain(name.clone()))),
            (Ok(_), Some(member), ..) => Some(Ok(expel(name, member))),
            (Ok(_), None, Installation::K3s(_), _) => Some(Ok(Action::Remove(name.clone()))),
            (Ok(_), None, Installation::Unknown | Installation::None(_), registration) => registration.as_ref().map(|registration| self.forget(name, installation, registration)),
        }
    }

    fn forget(&self, name: &NodeName, installation: &Installation, registration: &Registration) -> Result<Action, Reason> {
        let Registration { node, occupants, volumes, .. } = registration;
        let is_same = |current: &str, former: &str| !current.is_empty() && current.eq_ignore_ascii_case(former);
        let has_ended = match installation {
            Installation::None(system) =>
                is_same(&system.machine_id, &node.system.machine_id) && (is_same(&system.boot_id, &node.system.boot_id) || is_same(&system.system_uuid, &node.system.system_uuid)),
            Installation::Unknown | Installation::K3s(_) => false,
        };
        match (has_ended || node.system.machine_id.is_empty(), self.members.fenced.contains(name)) {
            (false, false) => Err(Reason::Unfenced(name.clone())),
            (false, true) if registration.is_ready() => Err(Reason::Reporting(name.clone())),
            _ if registration.is_vacant() && volumes.is_empty() => Ok(Action::Forget { node: name.clone(), uid: node.uid.clone() }),
            _ if !node.is_out_of_service => Ok(Action::TakeOutOfService(name.clone())),
            _ => Err(Reason::Occupied { node: name.clone(), occupants: occupants.clone().unwrap_or_default(), volumes: volumes.clone() }),
        }
    }

    fn is_current(&self, name: &NodeName, host: &Host) -> bool {
        let Members { topology, tokens: Tokens { declared, .. }, .. } = self.members;
        let is_started = host.started.as_ref().is_some_and(|started| started.release == topology.release.version && Some(started.revision.as_str()) == topology.revision(name));
        is_started && host.accepts(declared) && host.configured.as_ref() == Some(declared) && (host.activity != Activity::Running || host.token.as_ref().is_none_or(|token| token == declared))
    }

    fn supports(&self, status: &Status) -> Result<(), Reason> {
        let members = self.observation.nodes.values().filter(|member| member.voter().is_some() || member.registration.is_some());
        let versions = members.filter_map(|member| Some((member.voter().map_or(Role::Agent, |_| Role::Server), member.release()?)));
        let former = status.release().filter(|_| status.voter().is_some());
        status.declared.map_or(Ok(()), |role| self.members.topology.release.version.supports(role, former, versions)).map_err(Reason::Release)
    }

    // --- [ENTRANCE]

    fn ready(&self) -> impl Iterator<Item = (&'view NodeName, &'view Status)> { self.observation.nodes.iter().filter(|(_, status)| status.votes()) }

    fn gateway(&self) -> Result<(&'view NodeName, &'view Host, Join), Reason> {
        let joins = self.ready().filter_map(|(name, status)| {
            let host = status.host()?;
            Some((name, host, Join { server: status.voter()?.address, authority: host.token.as_ref()?.authority.clone()? }))
        });
        let best = joins.max_by_key(|(_, host, _)| (host.accepts(&self.members.tokens.declared), host.activity == Activity::Running));
        best.ok_or_else(|| Reason::Unanswered(self.ready().map(|(name, _)| name.clone()).collect()))
    }

    fn lead(&self, node: &NodeName) -> Result<Action, Reason> {
        let declared = &self.members.tokens.declared;
        self.rotation().unwrap_or_else(|| match self.gateway()? {
            (_, host, _) if !host.accepts(declared) => self.admit(declared),
            (name, host, _) if host.activity != Activity::Running => Err(not_ready(name, host)),
            (.., join) => Ok(install(node, Phase::Joining(join))),
        })
    }

    fn is_led(&self, host: &Host) -> bool {
        let Phase::Joining(Join { server, authority }) = &host.phase else { return false };
        let is_ready = self.ready().any(|(_, status)| status.voter().is_some_and(|member| member.address == *server));
        is_ready && self.gateway().ok().is_none_or(|(.., join)| join.authority == *authority)
    }

    // --- [TOKENS]

    fn key(&self) -> Option<&'view TokenHash> { self.ready().filter_map(|(_, status)| status.host()?.database.as_ref()?.key.as_ref()).max().map(|key| &key.token) }

    fn token(&self, key: &TokenHash) -> Result<&Token, Reason> {
        let present = self.hosts().flat_map(|(_, host)| host.tokens()).find(|token| token.hash == *key);
        present.or_else(|| self.members.tokens.opening(key)).ok_or_else(|| Reason::UnknownToken(key.clone()))
    }

    fn open(&self, name: &NodeName, host: &Host) -> Option<Result<Action, Reason>> { host.sealed().map(|key| Ok(start(name, host, Some(self.token(key)?)))) }

    fn rotation(&self) -> Option<Result<Action, Reason>> {
        let key = self.key().filter(|key| **key != self.members.tokens.declared.hash)?;
        let through = self.ready().find_map(|(name, status)| {
            let host = status.host()?;
            let former = host.token.as_ref().filter(|token| token.hash == *key)?;
            Some(Action::Rotate { through: name.clone(), login: host.started.as_ref()?.token.clone(), former: former.clone() })
        });
        Some(through.map_or_else(|| self.admit(self.token(key)?), Ok))
    }

    fn admit(&self, token: &Token) -> Result<Action, Reason> {
        let (name, host, _) = self.gateway()?;
        self.observation.absence(name).map(|_| start(name, host, Some(token)))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn is_same_minor(version: Version, other: Version) -> bool { version.major == other.major && version.minor == other.minor }

fn install(node: &NodeName, phase: Phase) -> Action { Action::Install { node: node.clone(), phase } }
fn start(node: &NodeName, host: &Host, token: Option<&Token>) -> Action { Action::Start { node: node.clone(), expiration: host.expiration, token: token.cloned() } }
fn expel(node: &NodeName, member: &EtcdMember) -> Action { Action::Expel { node: node.clone(), member: member.clone() } }
fn unanswered(node: &NodeName) -> Reason { Reason::Unanswered([node.clone()].into()) }
fn not_ready(node: &NodeName, host: &Host) -> Reason { Reason::NotReady([(node.clone(), host.failure.clone())].into()) }
