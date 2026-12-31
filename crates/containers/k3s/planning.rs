use core::iter;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use zirbana_kubernetes::nodes::Drain;
use zirbana_machine::Machine;

use crate::configuration::{Join, NodeName, Phase, Role, Token, TokenHash, Tokens};
use crate::members::{Activity, Data, Host};
use crate::membership::{Action, Departure, Quorum, Reason, Topology};
use crate::observation::{EtcdMember, Installation, Observation, Registration, Seat, Status};
use crate::release::{InvalidVersion, Version};
use crate::snapshots::{Recovery, Stage, Storage};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [MEMBERS]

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

#[derive(Debug, Clone, Default)]
pub struct Policy {
    pub answer: Duration = Duration::from_secs(20),
    pub start: Duration = Duration::from_mins(10),
    pub grace: Duration = Duration::from_secs(30),
    pub drain: Drain = Drain { .. },
    pub deletes: BTreeSet<Data> = BTreeSet::new(),
}

// --- [ORDER]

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

// --- [COMPARISON]

#[derive(Debug, Clone, Copy)]
struct Comparison<'view> {
    name: &'view NodeName,
    declared: Option<Role>,
    status: &'view Status,
}

impl<'view> Comparison<'view> {
    fn host(self) -> Option<&'view Host> { self.status.host() }

    const fn is_unread(self) -> bool { matches!(self.status.installation, Installation::Unknown) }

    const fn voter(self) -> Option<&'view EtcdMember> { if let Some(Seat::Voter { member, .. }) = &self.status.seat { Some(member) } else { None } }

    fn release(self) -> Result<Option<Version>, Reason> {
        let release = match &self.status.installation {
            Installation::K3s(host) => host.release(),
            Installation::Unknown => self.status.registration.as_ref().map_or(Ok(None), Registration::release),
            Installation::None(_) => Ok(None),
        };
        release.map_err(|InvalidVersion(version)| Reason::Unreadable { node: self.name.clone(), version })
    }
}

struct Situation<'view> {
    members: Members<'view>,
    observation: &'view Observation,
    nodes: Vec<Comparison<'view>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [NEXT_ACTION]

impl Members<'_> {
    pub fn plan(&self, observation: &Observation) -> Result<Option<Action>, Reason> {
        let names = iter::chain(self.topology.members.keys(), observation.nodes.keys()).collect::<BTreeSet<_>>();
        let compare = |name| Comparison { name, declared: self.topology.role(name), status: observation.nodes.get(name).unwrap_or(const { &Status { .. } }) };
        let nodes = names.into_iter().map(compare).collect::<Vec<_>>();
        let foreign = nodes.iter().filter(|node| node.status.seat == Some(Seat::OtherCluster)).map(|node| node.name.clone()).collect::<BTreeSet<_>>();
        let quorum = Quorum { voters: nodes.iter().filter(|node| node.voter().is_some()).count() };
        let has_quorum = nodes.iter().filter(|node| node.status.votes()).count() >= quorum.needed();
        let situation = Situation { members: *self, observation, nodes };
        match (self.recovery, &observation.control_plane) {
            (Some(recovery @ Recovery { stage: Stage::Asked | Stage::Begun, .. }), _) => situation.halt(recovery).map(Some),
            (_, Err(failure)) => situation.awaken(failure.as_ref()).map(Some),
            (_, Ok(_)) if !foreign.is_empty() => Err(Reason::OtherCluster(foreign)),
            (_, Ok(_)) if !has_quorum => Err(Reason::NoQuorum { away: observation.away(), failure: None }),
            (_, Ok(_)) => situation.advance(),
        }
    }
}

impl<'view> Situation<'view> {
    fn hosts(&self) -> impl Iterator<Item = (&'view NodeName, &'view Host)> { self.nodes.iter().filter_map(|node| Some((node.name, node.host()?))) }

    // --- [RETURN_TO_A_SNAPSHOT]

    fn halt(&self, recovery: &Recovery) -> Result<Action, Reason> {
        let silent = self.nodes.iter().filter(|node| node.is_unread() && self.members.machines.contains_key(node.name)).map(|node| node.name.clone()).collect::<BTreeSet<_>>();
        silent.is_empty().ok_or(Reason::Unanswered(silent))?;
        let unproven = self.nodes.iter().find(|node| node.declared.is_some() && node.host().is_none() && !self.members.fenced.contains(node.name));
        unproven.map_or(Ok(()), |node| Err(Reason::Unfenced(node.name.clone())))?;
        let servers = self.nodes.iter().filter(|node| node.declared == Some(Role::Server) && !node.is_unread() && node.host().is_none_or(|host| host.role == Role::Server));
        let holds = |node: &&Comparison<'_>| recovery.snapshot.files.iter().any(|file| matches!(&file.storage, Storage::Server(holder) if holder == node.name));
        let first = servers.min_by_key(|node| !holds(node)).ok_or_else(|| Reason::Unanswered(self.members.topology.servers().cloned().collect()))?;
        Ok(Action::Halt { first: first.name.clone(), recovery: recovery.clone() })
    }

    // --- [SILENT_CONTROL_PLANE]

    fn awaken(&self, failure: Option<&String>) -> Result<Action, Reason> {
        let databases = self.hosts().filter_map(|(name, host)| Some((name, host, host.database.as_ref().filter(|database| database.member.is_some())?))).collect::<Vec<_>>();
        let after_reset = databases.iter().any(|(_, host, _)| host.is_reset());
        let holders = databases.into_iter().filter(|(_, host, _)| host.is_reset() == after_reset).collect::<Vec<_>>();
        let opening = holders.iter().filter_map(|(name, host, _)| self.open(name, host));
        let idle = holders
            .iter()
            .filter(|(_, host, _)| host.is_idle())
            .map(|(name, host, _)| Ok(if after_reset { Action::Resume { first: (*name).clone(), recovery: self.members.recovery.cloned() } } else { start(name, host, None) }));
        let correcting = holders.iter().filter(|(name, host, _)| self.is_correctable(name, host)).map(|(name, ..)| Ok(Action::Update { node: (*name).clone(), join: None }));
        let step = opening.chain(idle).chain(correcting).min_by_key(Result::is_err);
        step.unwrap_or_else(|| {
            let holding = holders.iter().map(|(name, ..)| *name).collect::<BTreeSet<_>>();
            let away = holders.iter().flat_map(|(.., database)| &database.members).filter(|name| !holding.contains(name)).cloned().collect::<BTreeSet<_>>();
            let has_quorum = after_reset || holding.len() >= Quorum { voters: holding.len() + away.len() }.needed();
            let is_awaited = |node: &&Comparison<'_>| node.is_unread() && (node.declared == Some(Role::Server) || self.observation.nodes.contains_key(node.name));
            let unanswered = self.nodes.iter().filter(is_awaited).map(|node| node.name.clone()).collect::<BTreeSet<_>>();
            match (holding.is_empty(), unanswered.is_empty()) {
                (false, _) if has_quorum => Err(Reason::NotReady(holders.into_iter().map(|(name, host, _)| (name.clone(), host.failure.clone())).collect())),
                (false, _) => Err(Reason::NoQuorum { away, failure: failure.cloned() }),
                (true, false) => Err(Reason::Unanswered(unanswered)),
                (true, true) => self.found(),
            }
        })
    }

    fn found(&self) -> Result<Action, Reason> {
        let founding = self.nodes.iter().find(|node| node.host().is_some_and(|host| host.phase == Phase::Founding));
        let founder = founding.or_else(|| self.nodes.iter().find(|node| node.declared == Some(Role::Server)));
        let &Comparison { name, declared, status } = founder.filter(|_| !self.members.topology.cluster.is_founded).ok_or(Reason::Stateless)?;
        let is_declared = |host: &Host| declared == Some(host.role);
        match status.host() {
            Some(host) if host.phase == Phase::Founding && host.activity != Activity::Stopped && host.failure.is_none() && (!is_declared(host) || self.is_current(name, host)) =>
                Err(not_ready(name, host)),
            Some(host) if !is_declared(host) => Ok(Action::Remove(name.clone())),
            Some(_) | None => Ok(Action::Found(name.clone())),
        }
    }

    fn is_correctable(&self, name: &NodeName, host: &Host) -> bool {
        let Topology { release, .. } = self.members.topology;
        let is_supported = matches!(host.release(), Ok(Some(version)) if is_same_minor(version, release.version) && version <= release.version);
        is_supported && host.failure.is_some() && self.members.topology.role(name) == Some(Role::Server) && host.opens_with(&self.members.tokens.declared) && !self.is_current(name, host)
    }

    // --- [TURNS]

    fn advance(&self) -> Result<Option<Action>, Reason> {
        let steps = self.rotation().map(|step| (Turn::Repair, step)).into_iter().chain(self.nodes.iter().filter_map(|node| self.turn(*node)));
        let steps = steps.sorted_by_key(|(turn, step)| (*turn, step.is_err()));
        let leading = steps.dedup_by(|(former, _), (turn, _)| former == turn || !matches!(turn, Turn::Member(Role::Agent, Progress::Unsettled) | Turn::Removal));
        leading.map(|(_, step)| step).min_by_key(Result::is_err).transpose()
    }

    fn turn(&self, node: Comparison<'_>) -> Option<(Turn, Result<Action, Reason>)> {
        let Comparison { name, declared, status: Status { installation, seat, registration } } = node;
        let is_as_declared = |registration: &Registration| registration.is_ready() && registration.release() == Ok(Some(self.members.topology.release.version));
        let (turn, step) = match (declared, seat, installation) {
            (Some(Role::Server), Some(Seat::Learner(member)), Installation::K3s(host)) if host.activity == Activity::Stopped && host.holds(&member.name) => (Turn::Repair, Ok(start(name, host, None))),
            (_, Some(Seat::Learner(member)), _) if declared == Some(Role::Server) || member.name.is_empty() => (Turn::Repair, Err(Reason::Joining(name.clone()))),
            (Some(Role::Server), Some(Seat::Voter { .. }), Installation::Unknown) => (Turn::Member(Role::Server, Progress::Outdated), Err(unanswered(name))),
            (Some(Role::Server), Some(Seat::Voter { member, .. }), Installation::K3s(host)) if host.holds(&member.name) => self.settle(node, host)?,
            (_, Some(Seat::Learner(member)), _) | (Some(Role::Server), Some(Seat::Voter { member, .. }), _) => (Turn::Repair, Ok(expel(name, member))),
            (_, Some(Seat::Voter { .. }), _) => (Turn::Dismissal, self.leave(node)?),
            (Some(Role::Server), ..) => (Turn::Enrollment, self.enroll(node)?),
            (Some(Role::Agent), _, Installation::Unknown) if registration.as_ref().is_some_and(is_as_declared) => return None,
            (Some(Role::Agent), _, Installation::Unknown) => (Turn::Member(Role::Agent, Progress::Outdated), Err(unanswered(name))),
            (Some(Role::Agent), _, Installation::K3s(host)) if host.role == Role::Agent && registration.is_some() => self.settle(node, host)?,
            (Some(Role::Agent), ..) => (Turn::Member(Role::Agent, Progress::Unsettled), self.enroll(node)?),
            (None, ..) => (Turn::Removal, self.leave(node)?),
        };
        let is_away = node.voter().is_some() && (!node.status.votes() || node.host().is_some_and(|host| host.activity != Activity::Running));
        Some((if is_away { Turn::Repair } else { turn }, step))
    }

    // --- [MEMBERS]

    fn enroll(&self, node: Comparison<'_>) -> Option<Result<Action, Reason>> {
        match &node.status.installation {
            Installation::Unknown => Some(Err(unanswered(node.name))),
            Installation::None(_) if node.status.registration.is_some() => self.leave(node),
            Installation::K3s(host) if node.declared != Some(host.role) => self.leave(node),
            Installation::None(_) | Installation::K3s(_) => Some(self.join(node)),
        }
    }

    fn join(&self, node: Comparison<'_>) -> Result<Action, Reason> {
        let is_beside = |other: &&Comparison<'_>| other.name == node.name || [node.declared, other.declared] == [Some(Role::Server); 2] && other.status.seat.is_none();
        let is_joining = |name: &NodeName, host: &Host| host.activity == Activity::Changing && host.failure.is_none() && host.database.is_none() && self.is_led(host) && self.is_current(name, host);
        let joining = self.nodes.iter().filter(is_beside).filter_map(|other| Some((other.name, other.host()?))).find(|(name, host)| is_joining(name, host));
        joining.map_or(Ok(()), |(name, host)| Err(not_ready(name, host)))?;
        (!self.members.unadmitted.contains(node.name)).ok_or_else(|| Reason::Unadmitted(node.name.clone()))?;
        self.supports(node)?;
        self.led(|join| Action::Join { node: node.name.clone(), join })
    }

    fn settle(&self, node: Comparison<'_>, host: &Host) -> Option<(Turn, Result<Action, Reason>)> {
        let Comparison { name, status: Status { registration, .. }, .. } = node;
        let is_voting = node.voter().is_none() || node.status.votes();
        let is_replicated = host.key().is_none_or(|key| Some(key) == self.key());
        let is_ready = host.activity == Activity::Running && registration.as_ref().is_some_and(Registration::is_ready) && is_voting && is_replicated;
        let is_led = host.role == Role::Server || self.is_led(host);
        let update = |join| Action::Update { node: name.clone(), join };
        let change = match (host.expiration, host.role) {
            (_, role) if host.opens_with(&self.members.tokens.declared) && !(is_led && self.is_current(name, host)) => Some(match role {
                Role::Server => Ok(update(None)),
                Role::Agent => self.led(|join| update(Some(join))),
            }),
            (Some(_), _) if is_ready || host.has_expired() => Some(Ok(start(name, host, None))),
            (Some(_) | None, _) => None,
        };
        let replaces_kubelet = matches!(host.release(), Ok(Some(version)) if !is_same_minor(version, self.members.topology.release.version));
        let has_pods = registration.as_ref().is_some_and(|registration| !registration.is_drained()) && (is_ready || is_led && !host.has_expired());
        let must_drain = replaces_kubelet && host.failure.is_none() && has_pods;
        let permitted = |step| {
            let permission = self.supports(node).and_then(|()| self.observation.permit(name, Departure::Temporary));
            (if is_ready { Progress::Outdated } else { Progress::Unsettled }, permission.and(step))
        };
        let (progress, step) = match (self.open(name, host), change, host.activity) {
            (Some(Err(_)), ..) => (Progress::Unsettled, self.leave(node)?),
            (Some(opening), ..) => (Progress::Unsettled, opening),
            (None, Some(change), _) if !must_drain => permitted(change),
            (None, Some(_), _) if is_ready => permitted(Ok(Action::Drain(name.clone()))),
            (None, _, Activity::Stopped) => (Progress::Unsettled, Ok(start(name, host, None))),
            (None, ..) if !is_ready => (Progress::Unsettled, Err(not_ready(name, host))),
            (None, ..) => registration.as_ref().filter(|registration| registration.is_withdrawn()).map(|_| (Progress::Unsettled, Ok(Action::Readmit(name.clone()))))?,
        };
        Some((Turn::Member(host.role, progress), step))
    }

    fn leave(&self, node: Comparison<'_>) -> Option<Result<Action, Reason>> {
        let Comparison { name, status: Status { installation, registration, .. }, .. } = node;
        let is_running = match installation {
            Installation::K3s(host) => host.activity == Activity::Running,
            Installation::Unknown => node.status.votes(),
            Installation::None(_) => false,
        };
        match (self.observation.permit(name, Departure::Final), node.voter(), installation, registration) {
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
        let is_started = host.started.as_ref().is_some_and(|started| started.release == Ok(topology.release.version) && Some(started.revision.as_str()) == topology.revision(name));
        is_started && host.accepts(declared) && host.configured.as_ref() == Some(declared) && (host.activity != Activity::Running || host.token.as_ref().is_none_or(|token| token == declared))
    }

    fn supports(&self, node: Comparison<'_>) -> Result<(), Reason> {
        let members = self.nodes.iter().filter(|member| member.voter().is_some() || member.status.registration.is_some());
        let versions = members.filter_map(|member| Some(member.release().transpose()?.map(|version| (member.voter().map_or(Role::Agent, |_| Role::Server), version))));
        let versions = versions.collect::<Result<Vec<_>, _>>()?;
        let former = node.voter().map_or(Ok(None), |_| node.release())?;
        node.declared.map_or(Ok(()), |role| self.members.topology.release.version.supports(role, former, versions)).map_err(Reason::Release)
    }

    // --- [ENTRANCE]

    fn ready(&self) -> impl Iterator<Item = Comparison<'view>> { self.nodes.iter().copied().filter(|node| node.status.votes()) }

    fn gateway(&self) -> Option<Comparison<'view>> { self.ready().max_by_key(|node| node.host().map(|host| (host.accepts(&self.members.tokens.declared), host.activity == Activity::Running))) }

    fn led(&self, act: impl FnOnce(Join) -> Action) -> Result<Action, Reason> {
        let gateway = self.gateway();
        let unanswered = || Reason::Unanswered(gateway.iter().map(|gateway| gateway.name.clone()).collect());
        let join = gateway.and_then(|gateway| Some((gateway.name, gateway.host()?, Join { server: gateway.voter()?.address, authority: gateway.host()?.authority()?.clone() })));
        match (self.rotation(), join) {
            (Some(step), _) => step,
            (None, None) => Err(unanswered()),
            (None, Some((_, host, _))) if !host.accepts(&self.members.tokens.declared) => self.admit(&self.members.tokens.declared),
            (None, Some((name, host, _))) if host.activity != Activity::Running => Err(not_ready(name, host)),
            (None, Some((.., join))) => Ok(act(join)),
        }
    }

    fn is_led(&self, host: &Host) -> bool {
        let leads = |Join { server, authority }: &Join| {
            let is_ready = self.ready().any(|node| node.voter().is_some_and(|member| member.address == *server));
            is_ready && self.gateway().and_then(Comparison::host).and_then(Host::authority).is_none_or(|current| current == authority)
        };
        matches!(&host.phase, Phase::Joining(join) if leads(join))
    }

    // --- [TOKENS]

    fn key(&self) -> Option<&'view TokenHash> { self.ready().filter_map(|node| node.host()?.database.as_ref()?.key.as_ref()).max().map(|key| &key.token) }

    fn token(&self, key: &TokenHash) -> Result<&Token, Reason> {
        let present = self.hosts().flat_map(|(_, host)| host.tokens()).find(|token| token.hash == *key);
        present.or_else(|| self.members.tokens.opening(key)).ok_or_else(|| Reason::UnknownToken(key.clone()))
    }

    fn open(&self, name: &NodeName, host: &Host) -> Option<Result<Action, Reason>> { host.sealed().map(|key| Ok(start(name, host, Some(self.token(key)?)))) }

    fn rotation(&self) -> Option<Result<Action, Reason>> {
        let key = self.key().filter(|key| **key != self.members.tokens.declared.hash)?;
        let through = self.ready().find_map(|node| {
            let host = node.host()?;
            let former = host.token.as_ref().filter(|token| token.hash == *key)?;
            Some(Action::Rotate { through: node.name.clone(), login: host.started.as_ref()?.token.clone(), former: former.clone() })
        });
        Some(through.map_or_else(|| self.admit(self.token(key)?), Ok))
    }

    fn admit(&self, token: &Token) -> Result<Action, Reason> {
        let entrance = self.ready().find_map(|node| Some((node.name, node.host()?)));
        let (name, host) = entrance.ok_or_else(|| Reason::Unanswered(self.ready().map(|node| node.name.clone()).collect()))?;
        self.observation.permit(name, Departure::Temporary).map(|_| start(name, host, Some(token)))
    }
}

const fn is_same_minor(version: Version, other: Version) -> bool { version.major == other.major && version.minor == other.minor }

// --- [CONSTRUCTION]

fn start(node: &NodeName, host: &Host, token: Option<&Token>) -> Action { Action::Start { node: node.clone(), expiration: host.expiration, token: token.cloned() } }

fn expel(node: &NodeName, member: &EtcdMember) -> Action { Action::Expel { node: node.clone(), member: member.clone() } }

fn unanswered(node: &NodeName) -> Reason { Reason::Unanswered([node.clone()].into()) }

fn not_ready(node: &NodeName, host: &Host) -> Reason { Reason::NotReady([(node.clone(), host.failure.clone())].into()) }
