use core::error::Error;
use core::net::{IpAddr, Ipv4Addr};
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use jiff::Timestamp;
use k8s_openapi::api::core::v1::NodeSystemInfo;
use nonempty_collections::{NEVec, nev};
use zirbana_k3s::Members;
use zirbana_k3s::configuration::{Cluster, InvalidToken, Node, NodeName, Phase, Role, Token, Tokens};
use zirbana_k3s::members::{Activity, BootstrapKey, Database, Expiration, Host, Started};
use zirbana_k3s::membership::{Absence, Action, Quorum, Reason, Topology};
use zirbana_k3s::observation::{Cordon, EtcdMember, Installation, Observation, Registration, Seat, Status};
use zirbana_k3s::release::{Release, Version};
use zirbana_k3s::snapshots::{Recovery, Snapshot, Stage};
use zirbana_kubernetes::nodes::{self, Occupancy, Occupant, Readiness};
use zirbana_machine::Machine;

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const HOSTS: [&str; 5] = ["a", "b", "c", "d", "e"];

pub(super) const TOKENS: [&str; 3] = ["first", "second", "third"];

pub(super) const OLDER: Version = Version { major: 1, minor: 36, patch: 8, revision: 1 };

pub(super) const NEWER: Version = Version { major: 1, minor: 37, patch: 4, revision: 1 };

const AUTHORITY: &str = "5a13ba5c2b9c4a6b0f3f6f5e8d1c7b2a5a13ba5c2b9c4a6b0f3f6f5e8d1c7b2a";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [HISTORIES]

#[derive(Debug, Clone)]
pub(super) struct Declaration {
    pub(super) servers: Vec<&'static str>,
    pub(super) agents: Vec<&'static str> = Vec::new(),
    pub(super) release: Version = OLDER,
    pub(super) token: &'static str = "first",
}

impl Declaration {
    fn topology(&self) -> Result<Topology, Box<dyn Error>> {
        let nodes = |names: &[&str]| names.iter().map(|&name| Node { name: name.into(), addresses: nev![address(name)], .. }).collect::<Vec<_>>();
        let cluster = Cluster { pods: nev!["10.42.0.0/16".parse()?], services: nev!["10.43.0.0/16".parse()?], .. };
        let servers = NEVec::try_from_vec(nodes(&self.servers)).ok_or("a cluster needs a server")?;
        Ok(Topology::new(cluster, Release { version: self.release, .. }, servers, nodes(&self.agents))?)
    }

    fn tokens(&self) -> Result<Tokens, InvalidToken> { Ok(Tokens { declared: self.token.parse()?, .. }) }

    fn role(&self, node: &NodeName) -> Option<Role> {
        let is_among = |names: &[&str]| names.iter().any(|name| NodeName::from(*name) == *node);
        is_among(&self.servers).then_some(Role::Server).or_else(|| is_among(&self.agents).then_some(Role::Agent))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Cut {
    Never,
    BeforeStart,
}

#[derive(Debug, Clone)]
pub(super) enum Event {
    Declare(Declaration),
    Step(Cut),
    PowerOff(&'static str),
    PowerOn(&'static str),
    Stop(&'static str),
    Replace(&'static str),
    Displace(&'static str),
    Expire(&'static str, Expiration),
    Outage,
    Save,
    Recover,
}

// --- [HOSTS]

#[derive(Debug, Clone)]
struct Computer {
    system: NodeSystemInfo,
    is_on: bool,
    k3s: Option<Installed>,
}

impl Computer {
    fn new(serial: u32) -> Self {
        let id = |kind: &str| format!("{kind}-{serial}");
        Self { system: NodeSystemInfo { machine_id: id("machine"), boot_id: id("boot"), system_uuid: id("uuid"), ..NodeSystemInfo::default() }, is_on: true, k3s: None }
    }
}

#[derive(Debug, Clone)]
struct Installed {
    host: Host,
    release: Version,
    revision: String,
    is_enabled: bool,
    has_left: bool,
}

impl Installed {
    fn start(&mut self) {
        self.is_enabled = true;
        let started = self.host.configured.clone().map(|token| Started { release: Ok(self.release), revision: self.revision.clone(), token, at: Timestamp::UNIX_EPOCH });
        self.host = Host { activity: Activity::Changing, started, expiration: None, failure: None, ..self.host.clone() };
    }
}

enum Launch {
    Failure(&'static str),
    Superseded,
    Waiting,
    NoCluster,
    Founding,
    Learning,
    Running,
}

// --- [WORLD]

#[derive(Debug, Clone)]
struct Saved {
    snapshot: Snapshot,
    key: BootstrapKey,
    nodes: BTreeMap<NodeName, Registration>,
    passwords: BTreeMap<NodeName, String>,
}

#[derive(Debug, Clone)]
pub(super) struct World {
    topology: Topology,
    tokens: Tokens,
    declaration: Declaration,
    computers: BTreeMap<NodeName, Computer>,
    members: Vec<EtcdMember>,
    nodes: BTreeMap<NodeName, Registration>,
    passwords: BTreeMap<NodeName, String>,
    key: Option<BootstrapKey>,
    saved: Option<Saved>,
    recovery: Option<Recovery>,
    replaced: BTreeSet<String>,
    fenced: BTreeSet<NodeName>,
    displaced: BTreeMap<String, NodeName>,
    clusters: usize,
    issued: u32,
}

impl World {
    pub(super) fn new(declaration: &Declaration) -> Result<Self, Box<dyn Error>> {
        let computers = HOSTS.into_iter().zip(1_u32..).map(|(name, serial)| (name.into(), Computer::new(serial))).collect::<BTreeMap<_, _>>();
        let issued = u32::try_from(computers.len())?;
        let (topology, tokens, declaration) = (declaration.topology()?, declaration.tokens()?, declaration.clone());
        Ok(Self {
            topology,
            tokens,
            declaration,
            computers,
            members: Vec::new(),
            nodes: BTreeMap::new(),
            passwords: BTreeMap::new(),
            key: None,
            saved: None,
            recovery: None,
            replaced: BTreeSet::new(),
            fenced: BTreeSet::new(),
            displaced: BTreeMap::new(),
            clusters: 0,
            issued,
        })
    }

    pub(super) fn history(events: impl IntoIterator<Item = Event>) -> Result<Self, Box<dyn Error>> {
        let mut events = events.into_iter();
        let Some(Event::Declare(first)) = events.next() else { return Err("a history begins with a declaration".into()) };
        let mut world = Self::new(&first)?;
        events.try_for_each(|event| world.happen(event))?;
        Ok(world)
    }

    fn issue(&mut self) -> u32 {
        self.issued += 1;
        self.issued
    }

    fn declare(&mut self, declaration: Declaration) -> Result<(), Box<dyn Error>> {
        (self.topology, self.tokens, self.declaration) = (declaration.topology()?, declaration.tokens()?, declaration);
        Ok(())
    }

    fn change_key(&mut self, token: Option<&Token>) {
        let revision = self.key.as_ref().map_or(1, |key| key.revision + 1);
        self.key = token.map(|token| BootstrapKey { revision, token: token.hash.clone() });
    }

    // --- [CONTROL_PLANE]

    fn holder(&self, member: &EtcdMember) -> Option<&Computer> {
        let computer = self.computers.get(&member.node())?;
        computer.k3s.as_ref().is_some_and(|k3s| k3s.host.holds(&member.name)).then_some(computer)
    }

    fn is_up(&self, member: &EtcdMember) -> bool {
        let k3s = self.holder(member).filter(|computer| computer.is_on).and_then(|computer| computer.k3s.as_ref());
        k3s.is_some_and(|Installed { host, .. }| host.activity != Activity::Stopped && host.failure.is_none() && !matches!(host.expiration, Some(Expiration::Passed(_))))
    }

    fn voters(&self) -> impl Iterator<Item = &EtcdMember> { self.members.iter().filter(|member| !member.is_learner) }

    fn up(&self) -> BTreeSet<NodeName> { self.voters().filter(|voter| self.is_up(voter)).map(EtcdMember::node).collect() }

    fn is_serving(&self) -> bool { self.voters().next().is_some() && self.up().len() >= Quorum { voters: self.voters().count() }.needed() }

    // --- [OBSERVATION]

    pub(super) fn observe(&self) -> Observation {
        let is_running = |member: &EtcdMember| self.holder(member).and_then(|computer| computer.k3s.as_ref()).is_some_and(|k3s| k3s.host.activity == Activity::Running);
        let is_serving = self.is_serving();
        let seat = |member: &EtcdMember| if member.is_learner { Seat::Learner(member.clone()) } else { Seat::Voter { member: member.clone(), is_ready: self.is_up(member) && is_running(member) } };
        let register = |registration: &Registration| {
            let is_open = registration.node.readiness == Readiness::Ready && registration.node.is_schedulable && !registration.node.is_out_of_service;
            Registration { occupants: registration.occupants.clone().filter(|_| !is_open), ..registration.clone() }
        };
        let nodes = self.computers.iter().map(|(name, Computer { system, is_on, k3s })| {
            let installation = match (is_on, k3s) {
                (false, _) => Installation::Unknown,
                (true, None) => Installation::None(system.clone().into()),
                (true, Some(k3s)) => Installation::K3s(k3s.host.clone().into()),
            };
            let member = self.members.iter().find(|member| is_serving && member.node() == *name);
            (name.clone(), Status { installation, seat: member.map(seat), registration: self.nodes.get(name).filter(|_| is_serving).map(register) })
        });
        let control_plane = is_serving.then(BTreeMap::new).ok_or_else(|| self.members.first().map(|_| "etcd has no leader".to_owned()));
        Observation { nodes: nodes.collect(), control_plane }
    }

    pub(super) fn plan(&self, observation: &Observation, fenced: &BTreeSet<NodeName>) -> Result<Option<Action>, Reason> {
        let machines = BTreeMap::from(HOSTS.map(|host| (NodeName::from(host), Machine::LOCAL)));
        Members { topology: &self.topology, tokens: &self.tokens, machines: &machines, fenced, recovery: self.recovery.as_ref(), .. }.plan(observation)
    }

    fn is_due(&self) -> bool { self.recovery.as_ref().is_some_and(|recovery| recovery.stage != Stage::Restored) }

    pub(super) fn step(&self, fenced: &BTreeSet<NodeName>) -> Result<Result<Option<Action>, Reason>, String> {
        let observation = self.observe();
        if self.is_serving() {
            let (voters, up) = (self.voters().count(), self.up());
            self.voters().map(EtcdMember::node).try_for_each(|node| {
                let (left, absence) = (up.iter().filter(|other| **other != node).count(), observation.absence(&node));
                let is_noticed = left < Quorum { voters }.needed();
                let is_safe = match absence {
                    Ok(Absence::Unnoticed) => !is_noticed,
                    Ok(Absence::Interrupting) => is_noticed && left + 1 == voters,
                    Err(_) => true,
                };
                is_safe.ok_or_else(|| format!("`{node}` may not go: {absence:?} with {up:?} of {voters} voters"))
            })?;
        }
        Ok(self.plan(&observation, fenced))
    }

    // --- [PASSAGE_OF_TIME]

    fn advance(&mut self) {
        const PASSES: usize = 4;
        let failed = self.computers.values_mut().filter(|computer| computer.is_on).filter_map(|computer| computer.k3s.as_mut());
        failed.filter(|k3s| k3s.is_enabled && k3s.host.failure.is_some()).for_each(Installed::start);
        for _ in 0..PASSES {
            self.computers.keys().cloned().collect::<Vec<_>>().iter().for_each(|name| self.launch(name));
            let is_serving = self.is_serving();
            if is_serving {
                self.promote();
                self.replicate();
            }
            self.report(is_serving);
        }
        if self.is_serving() && !self.is_due() {
            self.fenced.retain(|node| self.nodes.contains_key(node));
        }
    }

    fn launch(&mut self, name: &NodeName) {
        let (is_serving, serial) = (self.is_serving(), self.issue());
        let entrances = self.voters().filter(|voter| self.is_up(voter)).filter_map(|voter| {
            let host = &self.holder(voter)?.k3s.as_ref()?.host;
            Some((voter.address, host.started.as_ref().filter(|_| host.activity == Activity::Running)?.token.hash.clone()))
        });
        let entrances = entrances.collect::<BTreeMap<_, _>>();
        let (own, others) = self.members.iter().partition::<Vec<_>, _>(|member| member.node() == *name);
        let (own, has_learner) = (own.first().map(|&member| member.clone()), others.iter().any(|member| member.is_learner));
        let live = self.key.clone();
        if self.computers.get(name).and_then(|computer| computer.k3s.as_ref()?.host.database.as_ref()).is_some_and(|database| database.is_reset) {
            self.passwords.remove(name);
        }
        let former = self.passwords.get(name).cloned();
        let Some(Computer { system, is_on: true, k3s: Some(Installed { host, has_left, .. }) }) = self.computers.get_mut(name) else { return };
        if host.activity != Activity::Changing || host.failure.is_some() {
            return;
        }
        *has_left &= !matches!(host.phase, Phase::Joining(_));
        let configured = host.configured.as_ref().map(|token| token.hash.clone());
        let entrance = if let Phase::Joining(join) = &host.phase { entrances.get(&join.server).filter(|_| is_serving) } else { None };
        let is_let_in = entrance.is_some();
        let is_accepted = entrance.is_some_and(|token| Some(token) == configured.as_ref());
        let opens = host.database.as_ref().and_then(|database| database.key.as_ref()).is_none_or(|key| Some(&key.token) == configured.as_ref());
        let is_known = former.is_none_or(|id| id == system.machine_id);
        let launch = match (host.role, &host.database, &host.phase) {
            (Role::Server, None, _) if *has_left => Launch::Failure("its database left the cluster"),
            (Role::Server, None, Phase::Voting) => Launch::NoCluster,
            (Role::Server, None, Phase::Founding) => Launch::Founding,
            (Role::Server, Some(_), _) if !opens => Launch::Failure("bootstrap data already found and encrypted with different token"),
            (Role::Server, Some(Database { member, .. }), _) => match own {
                Some(own) if is_serving && !own.is_learner && member.as_ref() == Some(&own.name) && live.as_ref().is_some_and(|key| Some(&key.token) != configured.as_ref()) => Launch::Superseded,
                Some(own) if is_serving && !own.is_learner && member.as_ref() == Some(&own.name) && is_known => Launch::Running,
                Some(own) if is_serving && !own.is_learner && member.as_ref() == Some(&own.name) => Launch::Failure("node password rejected"),
                Some(_) | None => Launch::Waiting,
            },
            (Role::Server, None, Phase::Joining(_)) | (Role::Agent, ..) if !is_let_in => Launch::Waiting,
            (Role::Server, None, Phase::Joining(_)) | (Role::Agent, ..) if !is_accepted => Launch::Failure("the server does not accept the token"),
            (Role::Server, None, Phase::Joining(_)) if own.is_some() => Launch::Failure("duplicate node name found"),
            (Role::Server, None, Phase::Joining(_)) if has_learner => Launch::Waiting,
            (Role::Server, None, Phase::Joining(_)) => Launch::Learning,
            (Role::Agent, ..) if is_known => Launch::Running,
            (Role::Agent, ..) => Launch::Failure("node password rejected"),
        };
        match launch {
            Launch::Failure(reason) => host.failure = Some(reason.to_owned()),
            Launch::Superseded => {
                host.failure = Some("bootstrap data already found and encrypted with different token".to_owned());
                if let Some(database) = &mut host.database {
                    database.key = live;
                }
            }
            Launch::Waiting => (),
            Launch::NoCluster => host.activity = Activity::Stopped,
            Launch::Founding | Launch::Learning => {
                let member = EtcdMember { name: format!("{name}-{serial}"), address: address(&name.to_string()), is_learner: matches!(launch, Launch::Learning) };
                let founder = host.configured.clone().filter(|_| !member.is_learner);
                host.database = Some(Database { member: Some(member.name.clone()), ..Database::default() });
                self.members.push(member);
                if founder.is_some() {
                    self.clusters += 1;
                    self.change_key(founder.as_ref());
                    self.replicate();
                }
            }
            Launch::Running => {
                (host.activity, host.expiration) = (Activity::Running, None);
                if host.role == Role::Server {
                    (host.phase, host.token) = (Phase::Voting, host.configured.as_ref().and_then(secured));
                    host.database.iter_mut().for_each(|database| database.is_reset = false);
                }
                self.passwords.insert(name.clone(), system.machine_id.clone());
                let kubelet_version = host.started.iter().filter_map(|started| started.release.as_ref().ok()).join("");
                self.nodes.entry(name.clone()).or_insert_with(|| registration(name, serial)).node.system = NodeSystemInfo { kubelet_version, ..system.clone() };
            }
        }
    }

    fn promote(&mut self) {
        let promoted = self.members.iter().filter(|member| !member.is_learner || self.is_up(member)).map(|member| EtcdMember { is_learner: false, ..member.clone() }).collect::<Vec<_>>();
        self.members = promoted;
        let is_member = |host: &Host| self.members.iter().any(|member| host.holds(&member.name));
        for Computer { is_on, k3s, .. } in self.computers.values_mut() {
            let Some(Installed { host, has_left, .. }) = k3s.as_mut().filter(|_| *is_on) else { continue };
            if host.database.is_some() && host.activity != Activity::Stopped && host.failure.is_none() && !is_member(host) {
                (host.activity, host.database, *has_left) = (Activity::Changing, None, true);
            }
        }
    }

    fn replicate(&mut self) {
        let (key, members) = (self.key.clone(), self.voters().map(EtcdMember::node).collect::<BTreeSet<_>>());
        let names = self.members.iter().map(|member| member.name.clone()).collect::<Vec<_>>();
        for host in self.computers.values_mut().filter(|computer| computer.is_on).filter_map(|computer| computer.k3s.as_mut()).map(|k3s| &mut k3s.host) {
            let is_connected = host.activity != Activity::Stopped && host.failure.is_none() && names.iter().any(|name| host.holds(name));
            if let Some(database) = &mut host.database
                && is_connected
            {
                (database.key, database.members) = (key.clone(), members.clone());
            }
        }
    }

    fn report(&mut self, is_serving: bool) {
        for (name, Registration { node, occupants, .. }) in &mut self.nodes {
            let computer = self.computers.get(name).filter(|computer| computer.is_on && computer.system.machine_id == node.system.machine_id);
            let is_running = computer.and_then(|computer| computer.k3s.as_ref()).is_some_and(|k3s| k3s.host.activity == Activity::Running && k3s.host.failure.is_none());
            node.readiness = if is_serving && is_running { Readiness::Ready } else { Readiness::Silent { since: None } };
            match (&node.readiness, node.is_schedulable, node.is_out_of_service) {
                (Readiness::Ready, true, false) => *occupants = Some(vec![occupant()]),
                (Readiness::NotReady { .. } | Readiness::Silent { .. }, _, true) if is_serving => *occupants = Some(Vec::new()),
                _ => (),
            }
        }
    }

    // --- [EVENTS]

    fn boot(&mut self, name: &NodeName) {
        let serial = self.issue();
        let Some(computer) = self.computers.get_mut(name) else { return };
        (computer.is_on, computer.system.boot_id) = (true, format!("boot-{serial}"));
        match &mut computer.k3s {
            Some(k3s) if k3s.is_enabled => k3s.start(),
            Some(k3s) => k3s.host.activity = Activity::Stopped,
            None => (),
        }
    }

    fn exchange(&mut self, name: &NodeName) -> Option<String> {
        let left = self.voters().filter(|voter| voter.node() != *name && self.holder(voter).is_some()).count();
        let is_voter = self.voters().any(|voter| voter.node() == *name);
        if is_voter && left < (Quorum { voters: self.voters().count() }).needed() {
            return None;
        }
        let computer = Computer::new(self.issue());
        let former = self.computers.insert(name.clone(), computer)?.system.machine_id;
        self.nodes.get(name).filter(|registration| registration.node.system.machine_id == former).map(|_| former)
    }

    fn happen(&mut self, event: Event) -> Result<(), Box<dyn Error>> {
        let k3s = |world: &mut Self, name: &str, change: &dyn Fn(&mut Host)| {
            let computer = world.computers.get_mut(&NodeName::from(name)).filter(|computer| computer.is_on);
            computer.and_then(|computer| computer.k3s.as_mut()).into_iter().for_each(|k3s| change(&mut k3s.host));
        };
        match event {
            Event::Declare(declaration) => self.declare(declaration)?,
            Event::Step(cut) => self.step(&self.fenced)?.ok().flatten().map_or(Ok(()), |action| self.apply(&action, cut))?,
            Event::PowerOff(name) => self.computers.get_mut(&NodeName::from(name)).into_iter().for_each(|computer| computer.is_on = false),
            Event::PowerOn(name) if self.computers.get(&NodeName::from(name)).is_some_and(|computer| !computer.is_on) => self.boot(&name.into()),
            Event::PowerOn(_) => (),
            Event::Stop(name) => k3s(self, name, &|host| (host.activity, host.failure) = (Activity::Stopped, None)),
            Event::Expire(name, expiration) => k3s(self, name, &|host| host.expiration = (host.activity == Activity::Running).then_some(expiration)),
            Event::Outage => self.computers.iter().filter(|(_, computer)| computer.is_on).map(|(name, _)| name.clone()).collect::<Vec<_>>().iter().for_each(|name| self.boot(name)),
            Event::Replace(name) => {
                let stopped = self.exchange(&name.into()).map(|_| NodeName::from(name));
                self.fenced.extend(stopped);
            }
            Event::Displace(name) => {
                let running = self.exchange(&name.into());
                self.displaced.extend(running.map(|system| (system, name.into())));
            }
            Event::Save => self.saved = self.save().or_else(|| self.saved.take()),
            Event::Recover => self.recovery = self.saved.as_ref().map(|saved| Recovery::new(saved.snapshot.clone(), self.recovery.as_ref())),
        }
        self.advance();
        Ok(())
    }

    fn save(&self) -> Option<Saved> {
        let key = self.key.clone().filter(|_| self.is_serving())?;
        let snapshot = Snapshot { name: format!("trial-{}", self.issued), taken: Timestamp::UNIX_EPOCH, token: Some(key.token.clone()), files: Vec::new() };
        Some(Saved { snapshot, key, nodes: self.nodes.clone(), passwords: self.passwords.clone() })
    }

    // --- [ACTIONS]

    pub(super) fn apply(&mut self, action: &Action, cut: Cut) -> Result<(), String> {
        self.risk(action).map_or(Ok(()), |risk| Err(format!("{action}, and that {risk}")))?;
        if let Some(node) = action.new_member() {
            self.fenced.remove(node);
        }
        match action {
            Action::Found(node) => self.install(node, &Phase::Founding, cut),
            Action::Join { node, join } => self.install(node, &Phase::Joining(join.clone()), cut),
            Action::Update { node, join } => self.install(node, &join.clone().map_or(Phase::Voting, Phase::Joining), cut),
            Action::Halt { first, .. } => {
                let running = self.computers.values_mut().filter(|computer| computer.is_on).filter_map(|computer| computer.k3s.as_mut());
                running.for_each(|k3s| (k3s.is_enabled, k3s.host.activity, k3s.host.failure) = (false, Activity::Stopped, None));
                self.restore(first, cut);
            }
            Action::Restore { first, .. } => self.restore(first, cut),
            Action::Resume { first: node, .. } | Action::Start { node, token: None, .. } => self.k3s([node]).for_each(Installed::start),
            Action::Start { node, token, .. } => self.k3s([node]).for_each(|k3s| {
                (k3s.host.configured, k3s.host.phase) = (token.clone(), Phase::Voting);
                if cut == Cut::Never {
                    k3s.start();
                }
            }),
            Action::Rotate { through, former, .. } => {
                let declared = self.declaration.token.parse::<Token>().ok();
                self.k3s([through]).for_each(|k3s| k3s.host = Host { configured: Some(former.clone()), phase: Phase::Voting, token: declared.as_ref().and_then(secured), ..k3s.host.clone() });
                if cut == Cut::Never {
                    self.change_key(declared.as_ref());
                }
            }
            Action::Drain(node) => self.registration(node, |registration| {
                registration.cordon = if registration.node.is_schedulable { Some(Cordon::Convergence) } else { registration.cordon };
                (registration.node.is_schedulable, registration.occupants) = (false, Some(Vec::new()));
            }),
            Action::Readmit(node) => self.registration(node, |registration| {
                registration.node.is_out_of_service = false;
                registration.node.is_schedulable |= registration.cordon == Some(Cordon::Convergence);
                registration.cordon = registration.cordon.filter(|cordon| *cordon != Cordon::Convergence);
            }),
            Action::Expel { node, member } => {
                let is_leaving = self.declaration.role(node) != Some(Role::Server) && self.computers.get(node).is_some_and(|computer| computer.is_on);
                self.k3s([node]).filter(|_| is_leaving).for_each(|k3s| k3s.host.phase = Phase::Voting);
                self.members.retain(|other| other.name != member.name);
            }
            Action::Remove(node) => self.computers.get_mut(node).into_iter().for_each(|computer| computer.k3s = None),
            Action::TakeOutOfService(node) => self.registration(node, |registration| registration.node.is_out_of_service = true),
            Action::Forget { node, .. } => drop((self.nodes.remove(node), self.passwords.remove(node))),
        }
        self.advance();
        Ok(())
    }

    fn k3s<'node>(&mut self, nodes: impl IntoIterator<Item = &'node NodeName>) -> impl Iterator<Item = &mut Installed> {
        let nodes = nodes.into_iter().cloned().collect::<BTreeSet<_>>();
        self.computers.iter_mut().filter(move |(name, _)| nodes.contains(*name)).filter_map(|(_, computer)| computer.k3s.as_mut())
    }

    fn registration(&mut self, node: &NodeName, change: impl FnOnce(&mut Registration)) { self.nodes.get_mut(node).map_or((), change) }

    fn restore(&mut self, first: &NodeName, cut: Cut) {
        let (serial, revision, release) = (self.issue(), self.topology.revision(first).map_or_default(str::to_owned), self.topology.release.version);
        let (Some(saved), Some(computer)) = (self.saved.clone(), self.computers.get_mut(first)) else { return };
        let token = TOKENS.into_iter().filter_map(|token| token.parse::<Token>().ok()).find(|token| token.hash == saved.key.token);
        let member = EtcdMember { name: format!("{first}-{serial}"), address: address(&first.to_string()), is_learner: false };
        let database = Database { member: Some(member.name.clone()), key: Some(saved.key.clone()), members: [first.clone()].into(), is_reset: true };
        let former = computer.k3s.take().map_or_else(|| installed(Role::Server), |k3s| k3s.host);
        let host =
            Host { activity: Activity::Stopped, phase: Phase::Voting, token: token.as_ref().and_then(secured), configured: token, expiration: None, database: Some(database), failure: None, ..former };
        computer.k3s = Some(Installed { host, release, revision, is_enabled: false, has_left: false });
        self.replaced.extend(self.members.drain(..).map(|member| member.name));
        (self.members, self.key, self.nodes, self.passwords) = (vec![member], Some(saved.key), saved.nodes, saved.passwords);
        if cut == Cut::Never {
            let others = self.computers.iter_mut().filter(|(name, computer)| *name != first && computer.is_on).filter_map(|(_, computer)| computer.k3s.as_mut());
            others.for_each(|k3s| (k3s.host.phase, k3s.host.database, k3s.has_left) = (Phase::Voting, None, false));
        }
        let stage = if cut == Cut::Never { Stage::Restored } else { Stage::Begun };
        self.recovery.iter_mut().for_each(|recovery| recovery.stage = stage);
    }

    fn install(&mut self, node: &NodeName, phase: &Phase, cut: Cut) {
        let (Some(role), Some(revision)) = (self.declaration.role(node), self.topology.revision(node).map(str::to_owned)) else { return };
        let (release, configured) = (self.topology.release.version, self.declaration.token.parse::<Token>().ok());
        if matches!(phase, Phase::Joining(_)) {
            self.passwords.remove(node);
        }
        let Some(computer) = self.computers.get_mut(node) else { return };
        let is_cleared = role == Role::Server && *phase != Phase::Voting;
        let fresh = Host { phase: phase.clone(), configured, ..installed(role) };
        let (former, is_enabled, has_left) = computer.k3s.take().map_or((None, false, false), |k3s| (Some(k3s.host), k3s.is_enabled, k3s.has_left && !is_cleared));
        let host = match former {
            Some(former) if is_cleared => Host { started: former.started, token: former.token, ..fresh },
            Some(former) => Host { phase: phase.clone(), configured: fresh.configured, ..former },
            None => fresh,
        };
        computer.k3s = Some(Installed { host, release, revision, is_enabled, has_left });
        if cut == Cut::Never {
            self.k3s([node]).for_each(Installed::start);
        }
    }

    // --- [RISKS]

    fn risk(&self, action: &Action) -> Option<String> {
        let (voters, up) = (self.voters().count(), self.up());
        let restarted = match action {
            Action::Found(node) | Action::Join { node, .. } | Action::Update { node, .. } | Action::Remove(node) | Action::Start { node, .. } | Action::Resume { first: node, .. } =>
                BTreeSet::from([node.clone()]),
            Action::Halt { .. }
            | Action::Restore { .. }
            | Action::Rotate { .. }
            | Action::Drain(_)
            | Action::Readmit(_)
            | Action::Expel { .. }
            | Action::TakeOutOfService(_)
            | Action::Forget { .. } => BTreeSet::new(),
        };
        let (left, away) = (up.difference(&restarted).count(), up.intersection(&restarted).count());
        let is_alone = away == 1 && left + 1 == voters;
        let takes_quorum = self.is_serving() && away > 0 && left < (Quorum { voters }).needed() && !is_alone;
        let votes = |node: &NodeName| self.voters().any(|voter| voter.node() == *node && self.holder(voter).is_some());
        let host = |node: &NodeName| self.computers.get(node).and_then(|computer| computer.k3s.as_ref()).map(|k3s| &k3s.host);
        let opens = |node: &NodeName, token: &Token| host(node).and_then(|host| host.database.as_ref()?.key.as_ref()).is_none_or(|key| key.token == token.hash);
        let has_former = |node: &NodeName| host(node).and_then(|host| host.database.as_ref()?.member.as_ref()).is_some_and(|member| self.replaced.contains(member));
        let risk = match action {
            _ if takes_quorum => Some("takes the quorum"),
            Action::Found(_) if self.voters().any(|voter| self.holder(voter).is_some()) => Some("makes a second cluster beside a living one"),
            Action::Found(node) | Action::Join { node, .. } if votes(node) => Some("deletes a database that votes"),
            Action::Remove(node) if votes(node) => Some("removes a server that votes"),
            Action::Found(_) if self.is_due() => Some("makes a cluster in the place of a snapshot"),
            Action::Resume { .. } if self.computers.keys().any(has_former) => Some("starts the restored cluster beside a former database"),
            Action::Start { node, .. } if has_former(node) => Some("starts a database that a snapshot has replaced"),
            Action::Start { node, token: Some(token), .. } if !opens(node, token) => Some("starts a server with a token that does not open its database"),
            Action::Rotate { through, login, .. } if host(through).is_none_or(|host| host.started.as_ref().is_none_or(|started| started.token != *login)) =>
                Some("is refused, as the server started with another token"),
            Action::Rotate { through, .. } if host(through).and_then(|host| host.token.as_ref()).map(|token| &token.hash) != self.key.as_ref().map(|key| &key.token) =>
                Some("goes through a server that believes in another token"),
            Action::Expel { member, .. } if !member.is_learner => {
                let others = self.voters().filter(|voter| voter.name != member.name).collect::<Vec<_>>();
                let is_lost = others.iter().filter(|voter| self.is_up(voter)).count() < (Quorum { voters: others.len() }).needed();
                is_lost.then_some("leaves no quorum")
            }
            Action::TakeOutOfService(node) | Action::Forget { node, .. } => {
                let system = self.nodes.get(node).map(|registration| &registration.node.system.machine_id);
                let is_present = self.computers.get(node).is_some_and(|computer| Some(&computer.system.machine_id) == system && computer.k3s.is_some());
                let is_displaced = system.is_some_and(|system| self.displaced.contains_key(system));
                (is_present || is_displaced).then_some("gives up a host that may still run its pods")
            }
            Action::Update { node, .. } if self.declaration.token.parse::<Token>().is_ok_and(|token| !opens(node, &token)) => Some("gives a server a token that does not open its database"),
            Action::Update { node, .. } => {
                let host = host(node);
                let is_replaced = host.and_then(|host| host.started.as_ref()).is_some_and(|started| started.release != Ok(self.topology.release.version));
                let is_healthy = host.is_some_and(|host| host.activity == Activity::Running && !matches!(host.expiration, Some(Expiration::Passed(_))));
                let is_occupied = self.nodes.get(node).and_then(|registration| registration.occupants.as_ref()).is_some_and(|occupants| !occupants.is_empty());
                (is_replaced && is_healthy && is_occupied).then_some("ends pods that nobody moved")
            }
            _ => None,
        };
        risk.map(str::to_owned)
    }

    // --- [END]

    pub(super) fn settle(mut self) -> Result<(), String> {
        const STEPS: usize = 200;
        let declared = self.declaration.clone();
        let off = self.computers.iter().filter(|(_, computer)| !computer.is_on).map(|(name, _)| name.clone()).collect::<Vec<_>>();
        off.iter().for_each(|name| self.boot(name));
        self.advance();
        for _ in 0..STEPS {
            match self.step(&self.fenced)? {
                Ok(None) if self.declaration.token == declared.token => return self.unmet(),
                Ok(None) => self.declare(declared.clone()).map_err(|failure| failure.to_string())?,
                Err(Reason::UnknownToken(hash)) if let Some(token) = TOKENS.into_iter().find(|token| token.parse::<Token>().is_ok_and(|token| token.hash == hash)) =>
                    self.declare(Declaration { token, ..self.declaration.clone() }).map_err(|failure| failure.to_string())?,
                Err(Reason::Unfenced(node)) => {
                    self.displaced.retain(|_, name| *name != node);
                    self.fenced.insert(node);
                }
                Err(Reason::Unanswered(_)) if self.is_due() => self.recovery = None,
                Err(reason) => return Err(format!("nobody goes on, as {reason}")),
                Ok(Some(action)) => self.apply(&action, Cut::Never)?,
            }
        }
        Err(format!("no end after {STEPS} steps"))
    }

    fn unmet(mut self) -> Result<(), String> {
        let is_token = |token: Option<&Token>| token == Some(&self.tokens.declared);
        let voters = self.voters().map(EtcdMember::node).collect::<BTreeSet<_>>();
        let nodes = self.nodes.keys().cloned().collect::<BTreeSet<_>>();
        let servers = self.declaration.servers.iter().map(|&name| NodeName::from(name)).collect::<BTreeSet<_>>();
        let declared = self.declaration.agents.iter().map(|&name| NodeName::from(name)).chain(servers.clone()).collect::<BTreeSet<_>>();
        let is_open = |registration: &Registration| registration.node.readiness == Readiness::Ready && registration.node.is_schedulable && !registration.node.is_out_of_service;
        let is_as_declared = |(name, computer): (&NodeName, &Computer)| match (self.declaration.role(name), &computer.k3s) {
            (Some(role), Some(Installed { host, .. })) => {
                let is_started =
                    |started: &Started| Some(started.revision.as_str()) == self.topology.revision(name) && started.release == Ok(self.topology.release.version) && is_token(Some(&started.token));
                host.role == role && host.started.as_ref().is_some_and(is_started) && is_token(host.configured.as_ref())
            }
            (None, None) => true,
            (Some(_), None) | (None, Some(_)) => false,
        };
        let stays_out = |computer: &Computer| computer.k3s.as_ref().is_none_or(|k3s| k3s.host.role == Role::Agent || k3s.host.phase == Phase::Voting);
        let promises = [
            ("the servers vote", voters == servers && self.members.len() == voters.len()),
            ("the nodes are the declared ones", nodes == declared),
            ("every node takes pods", self.nodes.values().all(is_open)),
            ("every host runs what is declared", self.computers.iter().all(is_as_declared)),
            ("the declared token opens the database", self.key.as_ref().is_some_and(|key| key.token == self.tokens.declared.hash)),
            ("there was one cluster", self.clusters == 1),
            ("no server founds or joins a cluster by itself", self.computers.values().all(stays_out)),
        ];
        let broken = promises.iter().filter(|(_, is_kept)| !is_kept).map(|(promise, _)| *promise).join(", ");
        broken.is_empty().ok_or_else(|| format!("settled, and it does not hold that {broken}"))?;
        self.computers.keys().cloned().collect::<Vec<_>>().iter().for_each(|name| self.boot(name));
        self.advance();
        let is_back = self.is_serving() && self.nodes.values().all(|registration| registration.node.readiness == Readiness::Ready);
        is_back.ok_or_else(|| "settled, and it does not come back after a power failure".to_owned())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn secured(token: &Token) -> Option<Token> {
    let name = TOKENS.into_iter().find(|name| name.parse::<Token>().is_ok_and(|other| other == *token))?;
    format!("K10{AUTHORITY}::server:{name}").parse().ok()
}

const fn installed(role: Role) -> Host {
    Host { role, activity: Activity::Stopped, phase: Phase::Voting, configured: None, started: None, expiration: None, token: None, database: None, failure: None }
}

fn address(name: &str) -> IpAddr { Ipv4Addr::new(10, 0, 0, name.bytes().next().unwrap_or_default()).into() }

fn occupant() -> Occupant { Occupant { namespace: "shop".to_owned(), name: "api".to_owned(), uid: "api".to_owned(), losses: BTreeSet::new(), occupancy: Occupancy::Running } }

fn registration(name: &NodeName, serial: u32) -> Registration {
    let node = nodes::Node {
        name: name.to_string(),
        uid: format!("node-{serial}"),
        readiness: Readiness::Silent { since: None },
        is_schedulable: true,
        is_out_of_service: false,
        internal_addresses: vec![address(&name.to_string())],
        external_addresses: Vec::new(),
        system: NodeSystemInfo::default(),
    };
    Registration { node, cordon: None, occupants: Some(Vec::new()), volumes: BTreeSet::new() }
}
