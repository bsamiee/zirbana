use core::{net::IpAddr, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::{error::Report, path::Path};

use futures::future::{OptionFuture, join_all};
use ipnet::IpNet;
use itertools::{Itertools, chain};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use zirbana::machine::{
    Machine,
    upkeep::{KernelSetting, KernelValue, Upkeep},
};
use zirbana::names::Name;
use zirbana::network::Mesh;
use zirbana::reference::{Address, ComputeTarget, Id, Kind};
use zirbana::route::Ingress;
use zirbana_docker::Project;
use zirbana_firewall::{Change, Firewall, FirewallError, HostPolicy, IngressRule, Installed, Manager, Policy, Protocol};
use zirbana_machine::files::{Content, Node};
use zirbana_machine::sysctl;
use zirbana_provisioning::desired::ObservedState;
use zirbana_provisioning::record::Record;
use zirbana_ssh::Client;

use crate::DeploymentError;
use crate::changes::comparison::{Field, Reading, private_readings};
use crate::changes::observation::ResourceObservation;
use crate::host::ownership;
use crate::machines::connections::unreached;
use crate::machines::hosts::Facts;
use crate::network::connectivity::Connectivity;
use crate::operator::{Claimed, Operator};
use crate::state::work::machines::{InstalledRules, Runtime};
use crate::state::work::steps::{StepKind, operation_timeout};
use crate::state::{Snapshot, is_operating};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct HostSettings {
    fields: Vec<Field>,
    unread: Vec<String>,
    pub(crate) profile: Option<Vec<u8>>,
    firewall: Result<Option<Installed>, FirewallError>,
    manager: Option<Manager>,
}

impl HostSettings {
    pub(crate) async fn read(operator: &Operator<'_>, connection: &Client, machine: &Machine, state: &Snapshot) -> Self {
        let (host, owner, name) = (zirbana_machine::Machine::from(connection.clone()), ownership::owner(&operator.project).simple().to_string(), machine.id.name());
        let (declared, recorded) = (&machine.upkeep, recorded(state, name));

        // --- [READINGS]

        let packages = || declared.packages.iter().merge(recorded.into_iter().flat_map(|prior| &prior.packages)).dedup();
        let paths = || declared.files.keys().merge(recorded.into_iter().flat_map(|prior| prior.files.keys())).dedup();
        let keys = || declared.sysctls.keys().merge(recorded.into_iter().flat_map(|prior| prior.sysctls.keys())).dedup();
        let is_tuned = !declared.sysctls.is_empty() || state.has_profile(name);
        let root = host.root();
        let (installed, files, kernel, firewall, manager) = tokio::join!(
            OptionFuture::from(packages().next().map(|_| host.packages())),
            root.observe::<[u8; 32]>(paths().map(|path| Path::new(path.as_ref()))),
            sysctl::observe(&host, &owner, keys().map(AsRef::as_ref)),
            Firewall::observe(&host),
            OptionFuture::from(declared.firewall.then(|| Manager::active(&host))),
        );
        let (installed, manager) = (installed.transpose(), manager.transpose());
        let failures = [installed.as_ref().err(), files.as_ref().err(), kernel.as_ref().err().filter(|_| is_tuned), manager.as_ref().err()];
        let unread = failures.into_iter().flatten().map(|error| Report::new(error).to_string()).collect();
        let (installed, files, kernel) = (installed.as_ref().ok().and_then(Option::as_ref), files.as_ref().ok(), kernel.as_ref().ok());

        // --- [COMPARISON]

        let upkeeps = [Some(declared), recorded];
        let missing = files.map_or(Reading::Unknown, |_| Reading::Absent);
        let compared = |name: String, [stated, former]: [Option<Value>; 2], observed: Reading| Field::compared(format!("upkeep.{name}"), [stated.into(), Reading::known(former), observed]);
        let packages = packages().filter_map(|package| {
            let stated = upkeeps.map(|upkeep| upkeep?.packages.contains(package).then_some(Value::Bool(true)));
            compared(format!("packages.{package}"), stated, Reading::known(installed.map(|installed| installed.iter().any(|present| present.is_installed_as(package.as_ref())))))
        });
        let files = paths().flat_map(|path| {
            let stated = upkeeps.map(|upkeep| upkeep?.files.get(path));
            let present = files.and_then(|files| if let Node::File(file) = files.get(Path::new(path.as_ref()))? { Some(file) } else { None });
            let mode = present.map_or_else(|| missing.clone(), |file| json!(format!("{:04o}", file.mode)).into());
            let ([declared, recorded], digest) = (stated.map(|file| Some(<[u8; 32]>::from(Sha256::digest(file?.content.as_bytes())))), present.map(|file| file.content));
            let content = private_readings(declared.as_ref(), recorded.as_ref(), Reading::Unknown, digest.as_ref(), missing.clone());
            chain!(compared(format!("files.{path}.mode"), stated.map(|file| Some(json!(file?.mode))), mode), Field::compared(format!("upkeep.files.{path}.content"), content))
        });
        let sysctls = keys().filter_map(|key| {
            let stated = upkeeps.map(|upkeep| Some(json!(upkeep?.sysctls.get(key)?.as_ref().split_ascii_whitespace().join(" "))));
            compared(format!("sysctls.{key}"), stated, kernel.map_or(Reading::Unknown, |kernel| Reading::present(kernel.live.get::<str>(key.as_ref()))))
        });
        let [stated, former] = upkeeps.map(|upkeep| sysctl::profile(&settings(&upkeep?.sysctls)));
        let [lost, absent] = [recorded.is_some(), kernel.is_some()].map(|is_known| if is_known { Reading::Absent } else { Reading::Unknown });
        let profile = private_readings(stated.as_ref(), former.as_ref(), lost, kernel.and_then(|kernel| kernel.profile.as_ref()), absent);
        let fields = chain!(packages, files, sysctls, Field::compared("upkeep.sysctlProfile", profile)).collect();
        Self { fields, unread, profile: kernel.and_then(|kernel| kernel.profile.clone()), firewall, manager: manager.ok().flatten().flatten() }
    }

    pub(crate) fn changed_rules(&self, state: &Snapshot, project: &Project, machine: &Name) -> BTreeSet<Address> {
        let Ok(installed) = &self.firewall else { return BTreeSet::new() };
        let is_intact = installed.as_ref().is_none_or(|installed| installed.ruleset.is_current());
        let held = |owner| installed.as_ref().and_then(|installed| installed.owners.policy(owner)).unwrap_or(const { &Policy::NONE });
        let ruled = state.ruled(project, machine).into_iter();
        ruled.filter(|(_, (owner, policy))| held(*owner) != *policy || !is_intact && **policy != Policy::NONE).map(|(address, _)| address).collect()
    }
}

#[derive(Debug, derive_more::Display)]
pub(crate) enum FirewallRefusal<'host> {
    #[display("its firewall would shut out {caller}, from where this run logs in to {machine}. Add it to `operators`, or run `apply` from an address in them")]
    Excluded { machine: &'host Id<{ Kind::Machine }>, caller: IpAddr },
    #[display("{manager} manages the firewall of {machine} and would keep closed what `upkeep.firewall` opens. Turn it off there with `{}`, or leave out `upkeep.firewall`", manager.disabling())]
    Managed { machine: &'host Id<{ Kind::Machine }>, manager: Manager },
}

pub(crate) struct HostReview<'plan> {
    pub(crate) operator: &'plan Operator<'plan>,
    pub(crate) state: &'plan Snapshot,
    pub(crate) connectivity: Option<&'plan Connectivity<'plan>>,
}

impl HostReview<'_> {
    pub(crate) fn observation(&self, machine: &Machine, host: Option<(&Facts, &HostSettings)>) -> Option<ResourceObservation> {
        let Self { state, connectivity, .. } = *self;
        let name = machine.id.name();
        let runtime = Address::from(StepKind::Runtime(name));
        let Some((facts, settings)) = host else {
            let is_published = || connectivity.is_some_and(|connectivity| !connectivity.published(&machine.id).is_empty());
            let is_unread = state.has_profile(name) || state.rules_on(name).next().is_some() || state.record(&runtime).is_some() && (!machine.upkeep.is_empty() || is_published());
            return is_unread.then(|| ObservedState::Unread("its upkeep configuration could not be read without an SSH connection".to_owned()).into());
        };
        let engine = state.outputs::<Runtime>(&runtime).and_then(Option::as_deref);
        let engine = engine.or_else(|| state.work_of::<Runtime>(&runtime)?.engine.id());
        let identity = [
            Field::compared("hostKey", [Reading::Unknown, Reading::known(state.hosts.get(name)), Reading::known(facts.host_key.as_ref())]),
            Field::compared("engine", [Reading::Unknown, Reading::known(engine), Reading::known(facts.engine())]),
        ];
        let desired = connectivity.map(|connectivity| connectivity.host_policy(machine, facts));
        let (rules, unruled) = self.rules(machine, settings, desired.as_ref());
        let is_unaddressed = machine.upkeep.firewall && connectivity.is_some() && facts.addresses().is_none();
        let unaddressed = is_unaddressed.then(|| "host addresses for the firewall policy could not be read".to_owned());
        let unread = settings.unread.iter().cloned().chain(unruled).chain(unaddressed).join("; ");
        let fields = identity.into_iter().flatten().chain(settings.fields.iter().cloned()).chain(rules).collect();
        let state = Some(unread).filter(|reasons| !reasons.is_empty()).map_or(ObservedState::Current, ObservedState::Unread);
        Some(ResourceObservation { fields, ..state.into() })
    }

    fn rules(&self, machine: &Machine, settings: &HostSettings, desired: Option<&Policy>) -> (Vec<Field>, Option<String>) {
        let (state, name) = (self.state, machine.id.name());
        let (runtime, ruled) = (Address::from(StepKind::Runtime(name)), state.ruled(&self.operator.project, name));
        let is_installed = ruled.values().any(|(_, policy)| **policy != Policy::NONE);
        let is_expected = machine.upkeep.firewall || desired.is_some_and(|policy| *policy != Policy::NONE);
        let host = settings.firewall.as_ref().map(Option::as_ref);

        // --- [POLICIES]

        let shown = |policy: &Policy| Reading::from((*policy != Policy::NONE).then(|| json!(policy)));
        let held = |owner: Uuid| host.ok().flatten().and_then(|installed| installed.owners.policy(owner));
        let policies = ruled.iter().filter_map(|(address, &(owner, policy))| {
            let (field, declared) = if *address == runtime { ("policy".to_owned(), desired.map_or(Reading::Unknown, shown)) } else { (address.subject().to_string(), Reading::Unknown) };
            let observed = host.map_or(Reading::Unknown, |_| held(owner).map_or(Reading::Absent, shown));
            Field::compared(format!("upkeep.firewall.{field}"), [declared, shown(policy), observed])
        });

        // --- [RULESET]

        let ruleset = host.ok().flatten().filter(|_| ruled.values().any(|&(owner, policy)| *policy != Policy::NONE || held(owner).is_some())).map(|installed| &installed.ruleset);
        let admitted = ruleset.filter(|_| !matches!(self.operator.mesh(), Some(Mesh::Netbird(_))));
        let intact = [
            ("savedRules", json!(true), ruleset.map(|ruleset| json!(ruleset.is_saved))),
            ("bootUnit", json!(true), ruleset.map(|ruleset| json!(ruleset.is_enabled))),
            ("missingRules", json!([]), ruleset.map(|ruleset| json!(ruleset.difference.missing))),
            ("foreignRules", json!([]), ruleset.map(|ruleset| json!(ruleset.difference.foreign))),
            ("admittedInterfaces", json!([]), admitted.map(|ruleset| json!(ruleset.difference.admitted))),
        ];
        let intact = intact.into_iter().filter_map(|(field, expected, present)| {
            let [declared, recorded] = [is_expected, is_installed].map(|is_enabled| Reading::known(is_enabled.then_some(&expected)));
            Field::compared(format!("upkeep.firewall.{field}"), [declared, recorded, Reading::known(present)])
        });
        (policies.chain(intact).collect(), host.err().filter(|_| is_expected || is_installed).map(|error| Report::new(error).to_string()))
    }

    pub(crate) fn refusals<'host>(&self, machine: &'host Machine, (facts, settings): (&Facts, &HostSettings), is_whole: bool) -> Vec<FirewallRefusal<'host>> {
        let (state, name, change) = (self.state, machine.id.name(), if is_whole { Change::Set } else { Change::Open });
        let (runtime, changed) = (Address::from(StepKind::Runtime(name)), settings.changed_rules(state, &self.operator.project, name));
        let desired = self.connectivity.map(|connectivity| connectivity.host_policy(machine, facts));
        let is_kept = |policy: &Policy| *policy == Policy::NONE || !changed.contains(&runtime) && state.holds(&runtime, name, change, policy);
        let Some(policy) = desired.filter(|policy| !is_kept(policy)) else { return Vec::new() };
        let managed = settings.manager.map(|manager| FirewallRefusal::Managed { machine: &machine.id, manager });
        let excluded = || {
            let (caller, target) = facts.login?;
            let owners = settings.firewall.as_ref().ok()?.as_ref().map_or_default(|installed| installed.owners.clone());
            let (owner, next) = (state.rules_owner(&self.operator.project, &runtime, name), change.apply(state.policy(&runtime, name), &policy));
            let is_admitted = owners.with(owner, change, &next).admits(caller.ip(), target.port());
            (!is_admitted).then(|| FirewallRefusal::Excluded { machine: &machine.id, caller: caller.ip() })
        };
        managed.into_iter().chain(excluded()).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RECORDS]

impl Snapshot {
    pub(crate) fn has_profile(&self, name: &Name) -> bool {
        let mut requests = self.record(&StepKind::Runtime(name).into()).into_iter().flat_map(Record::requests);
        requests.any(|request| request.work_of::<Runtime>().is_some_and(|runtime| runtime.upkeep.is_some()))
    }

    pub(crate) fn rules(&self, address: &Address) -> impl Iterator<Item = (&Id<{ Kind::Machine }>, &InstalledRules)> {
        self.firewalls.get(address).into_iter().flatten().filter(|(machine, rules)| self.hosts.get(*machine) == Some(&rules.host_key))
    }

    pub(crate) fn rules_on(&self, machine: &Name) -> impl Iterator<Item = (&Address, &InstalledRules)> {
        self.firewalls.keys().filter_map(move |address| Some((address, self.rules(address).find(|(on, _)| on.name() == machine)?.1)))
    }

    pub(crate) fn policy(&self, address: &Address, machine: &Name) -> &Policy { self.rules(address).find(|(on, _)| on.name() == machine).map_or(const { &Policy::NONE }, |(_, rules)| &rules.policy) }

    pub(crate) fn host_rules(&self, machine: &Name) -> &Policy { self.policy(&StepKind::Runtime(machine).into(), machine) }

    pub(crate) fn holds(&self, address: &Address, machine: &Name, change: Change, policy: &Policy) -> bool {
        let current = self.policy(address, machine);
        change.apply(current, policy) == *current
    }

    pub(crate) fn left_ports(&self, process: &Address) -> Vec<(Id<{ Kind::Machine }>, Policy)> {
        let operation = process.operation();
        let left = self.rules(&operation).filter(|_| !self.replicas.contains_key(process));
        left.map(|(machine, _)| (machine.clone(), Policy::NONE)).collect()
    }

    pub(crate) fn ruled(&self, project: &Project, machine: &Name) -> BTreeMap<Address, (Uuid, &Policy)> {
        let runtime = Address::from(StepKind::Runtime(machine));
        let own = (self.rules_owner(project, &runtime, machine), self.policy(&runtime, machine));
        let recorded = self.rules_on(machine).map(|(address, rules)| (address.clone(), (rules.owner, &rules.policy)));
        recorded.chain([(runtime, own)]).collect()
    }

    fn rules_owner(&self, project: &Project, address: &Address, machine: &Name) -> Uuid {
        let owners = self.rules_on(machine).map(|(known, rules)| (known, rules.owner)).collect::<BTreeMap<_, _>>();
        let ruled = address.on_machine().1.iter().format("/").to_string();
        owners.get(address).copied().unwrap_or_else(|| unused_owner(ownership::owner(project), &ruled, &owners.into_values().collect()))
    }
}

fn unused_owner(namespace: Uuid, ruled: &str, taken: &BTreeSet<Uuid>) -> Uuid {
    let owner = Uuid::new_v5(&namespace, ruled.as_bytes());
    if taken.contains(&owner) { unused_owner(owner, ruled, taken) } else { owner }
}

fn recorded<'state>(state: &'state Snapshot, name: &Name) -> Option<&'state Upkeep> { Some(&state.work_of::<Runtime>(&Address::from(StepKind::Runtime(name)))?.upkeep.as_ref()?.declared) }

fn settings(values: &BTreeMap<KernelSetting, KernelValue>) -> BTreeMap<&str, String> { values.iter().map(|(key, value)| (key.as_ref(), value.to_string())).collect() }

// --- [RECONCILIATION]

impl Operator<'_> {
    pub(crate) async fn place_upkeep(&self, connection: &Client, wanted: &Upkeep, within: Duration) -> Result<(), DeploymentError> {
        let machine = zirbana_machine::Machine::from(connection.clone());
        let packages = wanted.packages.iter().map(AsRef::as_ref).collect_vec();
        machine.ensure_packages(&packages, within).await?;
        let files = wanted.files.iter().map(|(path, file)| (Path::new(path.as_ref()), Content::file(file.content.as_bytes(), file.mode.bits())));
        machine.root().place(files).await?;
        let owner = ownership::owner(&self.project).simple().to_string();
        sysctl::reconcile(&machine, &owner, &settings(&wanted.sysctls)).await?;
        Ok(())
    }
}

// --- [FIREWALL]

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
            self.state.mesh_policies(machine.id.name()).chain(self.state.node_policies(&[], &machine.id).map(|(policy, _)| policy)).fold(own, |joint, peers| &joint | &peers)
        });
        Policy { published: self.published(&machine.id), host }
    }

    pub(crate) fn copy_policies(&self, process: &Address) -> Vec<(Id<{ Kind::Machine }>, Policy)> {
        let ruled = |machine: Id<{ Kind::Machine }>| (machine.clone(), Policy { published: self.published_by(process, &machine), host: None });
        if self.state.replicas.contains_key(process) { self.reached(process).into_iter().map(ruled).collect() } else { self.state.left_ports(process) }
    }

    pub(crate) fn unruled(&self, process: &Address, change: Change) -> impl Iterator<Item = (Id<{ Kind::Machine }>, Policy)> {
        let address = process.operation();
        self.copy_policies(process).into_iter().filter(move |(machine, policy)| !self.state.holds(&address, machine.name(), change, policy))
    }
}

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
                Err(error) if let Some(holder) = error.holder() => {
                    tracing::info!(%process, %holder, "leaves the ports of its copies to the next apply, as somebody works on them");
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

    async fn rule(&self, address: &Address, machine: &Machine, host: &zirbana_machine::Machine, change: Change, policy: &Policy) -> Result<(), DeploymentError> {
        if self.state().holds(address, machine.id.name(), change, policy) { Ok(()) } else { self.install(address, machine, host, change, policy).await }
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
}
