use core::num::NonZero;

use futures::future::join_all;
use ipnet::IpNet;
use itertools::Itertools;
use zirbana::machine::Machine;
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, Id, Kind};
use zirbana::route::Ingress;
use zirbana_firewall::{Change, Firewall, HostPolicy, IngressRule, Policy, Protocol};

use super::connectivity::Connectivity;
use crate::DeploymentError;
use crate::machines::connections::unreached;
use crate::machines::hosts::Facts;
use crate::operator::Claimed;
use crate::state::work::machines::InstalledRules;
use crate::state::work::steps::{StepKind, operation_timeout};
use crate::state::{Snapshot, is_operating};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [POLICIES]

impl Connectivity<'_> {
    pub(crate) fn host_policy(&self, machine: &Machine, facts: &Facts) -> Policy {
        let (named, ssh) = (self.environment, facts.ssh_port);
        let host = machine.upkeep.firewall.then(|| {
            let ingress = self.public_ingress().filter(|ingress| ingress.machines().any(|entrance| *entrance == machine.id));
            let is_private = machine.server().is_some_and(|login| login.private == Some(true));
            let operators =
                named.ssh_sources(machine).map(IpNet::trunc).chain(self.ranges(&machine.id).filter(|_| is_private)).map(|source| IngressRule { protocol: Protocol::Tcp(ssh.into()), source });
            let public = ingress.into_iter().flat_map(Ingress::ports).filter_map(NonZero::new).collect();
            let own = HostPolicy { ssh: [ssh].into(), public, admissions: operators.collect(), ..HostPolicy::default() };
            self.state.mesh_policies(&machine.id).chain(self.state.node_policies(&[], &machine.id).map(|(policy, _)| policy)).fold(own, |joint, peers| &joint | &peers)
        });
        Policy { host, ..self.published(&machine.id) }
    }

    pub(crate) fn copy_policies(&self, process: &Address) -> Vec<(Id<{ Kind::Machine }>, Policy)> {
        let published = || self.published_by(process).into_iter().map(|(machine, policy)| (machine.clone(), policy)).collect();
        if self.state.replicas.contains_key(process) { published() } else { self.state.left_ports(process) }
    }

    pub(crate) fn unruled(&self, process: &Address, change: Change) -> impl Iterator<Item = (Id<{ Kind::Machine }>, Policy)> {
        let address = process.operation();
        self.copy_policies(process).into_iter().filter(move |(machine, policy)| !self.state.holds(&address, machine.name(), change, policy))
    }
}

// --- [RECONCILIATION]

impl Claimed<'_> {
    pub(crate) async fn rule_host(&self, machine: &Machine, host: &zirbana_machine::Machine, change: Change, policy: &Policy) -> Result<(), DeploymentError> {
        self.rule(&StepKind::Runtime(machine.id.name()).into(), machine, host, change, policy).await?;
        self.settle_connections(machine.id.name()).await
    }

    pub(crate) async fn clear_host(&self, machine: &Machine, host: &zirbana_machine::Machine) -> Result<(), DeploymentError> {
        let state = self.state();
        for address in state.ruled(&self.project, machine.id.name()).keys() {
            let clearing = async |claimed: &Claimed<'_>| claimed.install(address, machine, host, Change::Set, &Policy::NONE).await;
            self.briefly([address], clearing).await?;
        }
        Ok(())
    }

    pub(crate) async fn rule_copies(&self, process: &Address, change: Change, policies: impl IntoIterator<Item = (Id<{ Kind::Machine }>, Policy)>) -> Vec<(ComputeTarget, DeploymentError)> {
        let (state, address) = (self.state(), process.operation());
        let declared = policies.into_iter().filter_map(|(on, policy)| Some((self.declared_machine(&on, &state)?, policy)));
        let ruling = declared.filter(|(machine, _)| state.target(*machine).retains_work()).map(async |(machine, policy)| {
            let on = ComputeTarget::from(machine.id.clone());
            let ruling = async {
                let host = self.client(machine, &state).await.map_err(|source| unreached(&on, source))?.into();
                self.install(&address, machine, &host, change, &policy).await?;
                self.settle_connections(machine.id.name()).await
            };
            let ruled = ruling.await;
            Some((on, ruled.err()?))
        });
        join_all(ruling).await.into_iter().flatten().collect()
    }

    pub(crate) async fn settle_copies(&self, unsettled: impl Fn(&Snapshot, &Address) -> Vec<(Id<{ Kind::Machine }>, Policy)>) -> Vec<DeploymentError> {
        let state = self.state();
        let ruled = state.firewalls.keys().filter(|address| is_operating(address)).map(Address::subject);
        let processes = state.replicas.keys().cloned().chain(ruled).unique().filter(|process| !unsettled(&state, process).is_empty());
        let settling = processes.map(async |process| {
            let settling = self.briefly([process.operation()], async |claimed| {
                let refused = claimed.rule_copies(&process, Change::Set, unsettled(&claimed.state(), &process)).await;
                DeploymentError::all(refused.into_iter().map(|(_, error)| error))
            });
            match Box::pin(settling).await {
                Err(error) if error.is_held() => {
                    tracing::info!(%process, %error, "leaves the ports of its copies to the next apply, as somebody works on them");
                    None
                }
                settled => settled.err(),
            }
        });
        join_all(settling).await.into_iter().flatten().collect()
    }

    pub(crate) async fn admit_peers<'host>(&self, members: impl IntoIterator<Item = (&'host Id<{ Kind::Machine }>, &'host zirbana_machine::Machine, HostPolicy)>) -> Result<(), DeploymentError> {
        let state = self.state();
        let is_guarded = |member: &Name| state.host_rules(member).host.is_some() && self.claim.writes(&Address::from(StepKind::Runtime(member)));
        let guarded = members.into_iter().filter(|(member, ..)| is_guarded(member.name())).filter_map(|(member, host, peers)| Some((self.declared_machine(member, &state)?, host, peers)));
        let opening = guarded.map(async |(machine, host, peers)| {
            let opened = self.rule(&StepKind::Runtime(machine.id.name()).into(), machine, host, Change::Open, &Policy { host: Some(peers), ..Policy::NONE }).await;
            opened.map_err(|error| error.at(&machine.id))
        });
        DeploymentError::settled(opening).await
    }

    pub(crate) async fn install(&self, address: &Address, machine: &Machine, host: &zirbana_machine::Machine, change: Change, policy: &Policy) -> Result<(), DeploymentError> {
        let (state, name) = (self.state(), machine.id.name());
        let (policy, owner) = (change.apply(state.policy(address, name), policy), state.rules_owner(&self.project, address, name));
        self.claim.admit().await?;
        let policy = Firewall { machine: host, owner }.reconcile(change, &policy, operation_timeout(&StepKind::Runtime(name).into())).await?;
        let recording = self.claim.update(|Snapshot { firewalls, hosts, .. }| {
            let machines = firewalls.entry(address.clone()).or_default();
            machines.extend(hosts.get(&machine.id).map(|host_key| (machine.id.clone(), InstalledRules { owner, host_key: host_key.clone(), policy })));
            machines.retain(|machine, rules| rules.policy != Policy::NONE && hosts.get(machine) == Some(&rules.host_key));
            firewalls.retain(|_, machines| !machines.is_empty());
        });
        Ok(recording.await?)
    }

    async fn rule(&self, address: &Address, machine: &Machine, host: &zirbana_machine::Machine, change: Change, policy: &Policy) -> Result<(), DeploymentError> {
        if self.state().holds(address, machine.id.name(), change, policy) { Ok(()) } else { self.install(address, machine, host, change, policy).await }
    }
}
