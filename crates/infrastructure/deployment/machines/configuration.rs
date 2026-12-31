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
    upkeep::{KernelSetting, KernelValue, Maintenance, Upkeep},
};
use zirbana::names::{Name, PrivateText};
use zirbana::network::Mesh;
use zirbana::reference::{Address, ComputeTarget, Id, Kind};
use zirbana::route::{Ingress, Visibility};
use zirbana_docker::Project;
use zirbana_firewall::{Admission, Change, Firewall, FirewallError, Forwarding, HostPolicy, Installed, Manager, Policy, Protocol};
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
use crate::state::Snapshot;
use crate::state::work;
use crate::state::work::machines::{HostFile, HostUpkeep, InstalledRules, Runtime};
use crate::state::work::steps::{StepKind, operation_timeout};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(crate) enum Rules<'state> {
    Host,
    Copies(&'state Address),
}

pub(crate) struct Managed<'state> {
    pub(crate) firewall: bool,
    pub(crate) profile: bool,
    pub(crate) applied: Option<&'state Policy>,
}

impl Managed<'_> {
    pub(crate) const fn tracks_firewall(&self) -> bool { self.firewall || self.applied.is_some() }

    pub(crate) fn guards_host(&self) -> bool { self.applied.is_some_and(|policy| policy.host.is_some()) }
}

impl HostUpkeep {
    pub(crate) fn new(upkeep: &Upkeep, maintenance: Option<Maintenance>) -> Self {
        let files = upkeep.files.iter().map(|(path, file)| (path.clone(), HostFile { mode: file.mode, sha256: hex::encode(Sha256::digest(file.content.as_bytes())).into() })).collect();
        Self { packages: upkeep.packages.clone(), files, sysctls: upkeep.sysctls.clone(), firewall: upkeep.firewall, maintenance }
    }
}

// --- [OBSERVATIONS]

#[derive(Debug)]
pub(crate) struct HostSettings {
    fields: Vec<Field>,
    unread: Vec<String>,
    firewall: Option<Result<Option<Installed>, FirewallError>>,
    manager: Option<Manager>,
}

impl HostSettings {
    pub(crate) async fn read(operator: &Operator<'_>, connection: &Client, machine: &Machine, state: &Snapshot) -> Self {
        let (host, owner, name) = (zirbana_machine::Machine::from(connection.clone()), ownership::owner(&operator.project).simple().to_string(), machine.id.name());
        let (declared, recorded, managed, named) = (HostUpkeep::new(&machine.upkeep, None), recorded(state, name), state.managed(name), operator.environment);

        // --- [READINGS]

        let packages = || declared.packages.iter().merge(recorded.into_iter().flat_map(|prior| &prior.packages)).dedup();
        let paths = || declared.files.keys().merge(recorded.into_iter().flat_map(|prior| prior.files.keys())).dedup();
        let keys = || declared.sysctls.keys().merge(recorded.into_iter().flat_map(|prior| prior.sysctls.keys())).dedup();
        let has_profile = !declared.sysctls.is_empty() || managed.profile;
        let is_shared = named.machines.len() > 1 || !named.grants.is_empty() || state.leases().next().is_some();
        let has_private_routes = named.routes.iter().any(|route| route.visibility == Visibility::Private) && named.ingress.iter().flat_map(Ingress::machines).any(|entrance| *entrance == machine.id);
        let has_rules = is_shared || has_private_routes || declared.firewall || managed.tracks_firewall() || state.copy_rules(name).next().is_some();
        let root = host.root();
        let (installed, files, kernel, firewall, manager) = tokio::join!(
            OptionFuture::from(packages().next().map(|_| host.packages())),
            root.observe::<[u8; 32]>(paths().map(|path| Path::new(path.as_ref()))),
            OptionFuture::from(has_profile.then(|| sysctl::observe(&host, &owner, keys().map(AsRef::as_ref)))),
            OptionFuture::from(has_rules.then(|| Firewall::observe(&host))),
            OptionFuture::from(declared.firewall.then(|| Manager::active(&host))),
        );
        let (installed, kernel, manager) = (installed.transpose(), kernel.transpose(), manager.transpose());
        let unread = [installed.as_ref().err(), files.as_ref().err(), kernel.as_ref().err(), manager.as_ref().err()].into_iter().flatten().map(|error| Report::new(error).to_string()).collect();
        let (installed, files, kernel) = (installed.as_ref().ok().and_then(Option::as_ref), files.as_ref().ok(), kernel.as_ref().ok().and_then(Option::as_ref));

        // --- [COMPARISON]

        let upkeeps = [Some(&declared), recorded];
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
            let ([declared, recorded], digest) = (stated.map(|file| Some(&file?.sha256)), present.map(|file| PrivateText::from(hex::encode(file.content))));
            let content = private_readings(declared, recorded, Reading::Unknown, digest.as_ref(), missing.clone());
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
        Self { fields, unread, firewall, manager: manager.ok().flatten().flatten() }
    }

    pub(crate) fn has_lost(&self, project: &Project, state: &Snapshot, rules: Rules<'_>, machine: &Name) -> bool {
        let (recorded, owner) = (state.rules(rules, machine), state.rules_owner(project, rules, machine));
        let is_held = |installed: &Installed| installed.ruleset.is_current() && installed.owners.policy(owner).is_some_and(|held| Change::Open.apply(held, recorded) == *held);
        let observed = self.firewall.as_ref().filter(|_| *recorded != Policy::NONE).and_then(|observed| observed.as_ref().ok());
        observed.is_some_and(|installed| !installed.as_ref().is_some_and(is_held))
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
    pub(crate) fn observation(&self, machine: &Machine, host: Option<(&Client, &Facts, &HostSettings)>) -> Option<ResourceObservation> {
        let Self { state, connectivity, .. } = *self;
        let (name, managed) = (machine.id.name(), state.managed(machine.id.name()));
        let runtime = Address::from(StepKind::Runtime(name));
        let Some((connection, facts, settings)) = host else {
            let is_managed = managed.profile || managed.tracks_firewall();
            let is_published = connectivity.is_some_and(|connectivity| !connectivity.published(&machine.id).is_empty());
            let has_settings = is_managed || !machine.upkeep.is_empty() || state.copy_rules(name).next().is_some() || is_published;
            let is_unread = has_settings && (is_managed || state.record(&runtime).is_some());
            return is_unread.then(|| ObservedState::Unread("its upkeep configuration could not be read without an SSH connection".to_owned()).into());
        };
        let engine = state.outputs::<Runtime>(&runtime).and_then(|prepared| prepared.engine.as_deref());
        let engine = engine.or_else(|| state.work_of::<Runtime>(&runtime)?.engine.id());
        let identity = [
            Field::compared("hostKey", [Reading::Unknown, Reading::known(state.hosts.get(name)), Reading::known(connection.host_key().to_openssh().ok())]),
            Field::compared("engine", [Reading::Unknown, Reading::known(engine), Reading::known(facts.engine())]),
        ];
        let desired = connectivity.map(|connectivity| connectivity.host_policy(machine, facts.ssh_port(connection.config().port)));
        let (rules, unruled) = self.rules(machine, settings, desired.as_ref(), &managed);
        let is_unaddressed = machine.upkeep.firewall && connectivity.is_some() && facts.addresses().is_none();
        let unaddressed = is_unaddressed.then(|| "host addresses for the firewall policy could not be read".to_owned());
        let unread = settings.unread.iter().cloned().chain(unruled).chain(unaddressed).join("; ");
        let fields = identity.into_iter().flatten().chain(settings.fields.iter().cloned()).chain(rules).collect();
        let state = Some(unread).filter(|reasons| !reasons.is_empty()).map_or(ObservedState::Current, ObservedState::Unread);
        Some(ResourceObservation { fields: BTreeMap::from([(None, fields)]), ..state.into() })
    }

    fn rules(&self, machine: &Machine, settings: &HostSettings, desired: Option<&Policy>, managed: &Managed<'_>) -> (Vec<Field>, Vec<String>) {
        let copied = || self.state.copy_rules(machine.id.name());
        let owner = ownership::owner(&self.operator.project);
        let enabled = |policy: &Policy| *policy != Policy::NONE;
        let is_expected = machine.upkeep.firewall || desired.is_some_and(enabled);
        let was_expected = recorded(self.state, machine.id.name()).is_some_and(|prior| prior.firewall);
        let is_managed = is_expected || managed.tracks_firewall();
        let reading = settings.firewall.as_ref().filter(|_| is_managed || copied().next().is_some());
        let host = reading.and_then(|reading| reading.as_ref().ok()).map(Option::as_ref);

        // --- [POLICIES]

        let shown = |policy: Option<&Policy>| policy.map_or(Reading::Unknown, |policy| enabled(policy).then(|| json!(policy)).into());
        let applied = managed.applied.filter(|policy| !was_expected || enabled(policy));
        let own = host.filter(|_| is_managed).map(|installed| installed.and_then(|installed| installed.owners.policy(owner)));
        let observed = own.map(|own| own.unwrap_or(const { &Policy::NONE }));
        let declared = if is_expected { shown(desired) } else { Reading::Absent };
        let copies = copied().filter_map(|(process, rules)| {
            let observed = host?.and_then(|installed| installed.owners.policy(rules.owner));
            Field::compared(format!("upkeep.firewall.{process}"), [Reading::Unknown, json!(rules.policy).into(), observed.map(|policy| json!(policy)).into()])
        });

        // --- [RULESET]

        let is_installed = applied.is_some_and(enabled) || copied().next().is_some();
        let ruleset = host.flatten().filter(|_| is_installed || own.flatten().is_some()).map(|installed| &installed.ruleset);
        let admitted = ruleset.filter(|_| !matches!(self.operator.mesh(), Some(Mesh::Netbird(_))));
        let intact = [
            ("savedRules", json!(true), ruleset.map(|ruleset| json!(ruleset.is_saved))),
            ("bootUnit", json!(true), ruleset.map(|ruleset| json!(ruleset.is_enabled))),
            ("missingRules", json!([]), ruleset.map(|ruleset| json!(ruleset.difference.missing))),
            ("foreignRules", json!([]), ruleset.map(|ruleset| json!(ruleset.difference.foreign))),
            ("admittedInterfaces", json!([]), admitted.map(|ruleset| json!(ruleset.difference.admitted))),
        ];
        let intact = intact.into_iter().map(|(field, expected, present)| {
            let [declared, recorded] = [is_expected, is_installed].map(|is_enabled| Reading::known(is_enabled.then_some(&expected)));
            Field::compared(format!("upkeep.firewall.{field}"), [declared, recorded, Reading::known(present)])
        });
        let policy = [
            Field::compared("upkeep.firewall.enabled", [json!(is_expected).into(), Reading::known(applied.map(enabled)), Reading::known(observed.map(enabled))]),
            Field::compared("upkeep.firewall.policy", [declared, shown(applied), shown(observed)]),
        ];
        let failed = reading.and_then(|reading| reading.as_ref().err()).map(|error| Report::new(error).to_string());
        let unrecorded = (was_expected && applied.is_none()).then(|| "the policy that `apply` recorded for its firewall is missing".to_owned());
        (policy.into_iter().chain(intact).flatten().chain(copies).collect(), failed.into_iter().chain(unrecorded).collect())
    }

    pub(crate) fn refusals<'host>(&self, machine: &'host Machine, (connection, facts, settings): (&Client, &Facts, &HostSettings), is_whole: bool) -> Vec<FirewallRefusal<'host>> {
        let (change, current) = (if is_whole { Change::Set } else { Change::Open }, self.state.rules(Rules::Host, machine.id.name()));
        let desired = self.connectivity.map(|connectivity| connectivity.host_policy(machine, facts.ssh_port(connection.config().port)));
        let is_lost = settings.has_lost(&self.operator.project, self.state, Rules::Host, machine.id.name());
        let Some(policy) = desired.filter(|policy| *policy != Policy::NONE && (is_lost || change.apply(current, policy) != *current)) else { return Vec::new() };
        let managed = settings.manager.map(|manager| FirewallRefusal::Managed { machine: &machine.id, manager });
        let excluded = || {
            let (caller, target) = facts.login?;
            let owners = settings.firewall.as_ref()?.as_ref().ok()?.as_ref().map_or_default(|installed| installed.owners.clone());
            let is_admitted = owners.with(ownership::owner(&self.operator.project), change, &change.apply(current, &policy)).admits(caller.ip(), target.port());
            (!is_admitted).then(|| FirewallRefusal::Excluded { machine: &machine.id, caller: caller.ip() })
        };
        managed.into_iter().chain(excluded()).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RECONCILIATION]

impl Snapshot {
    pub(crate) fn managed(&self, name: &Name) -> Managed<'_> {
        let runtime = Address::from(StepKind::Runtime(name));
        let declared = self.declared.iter().flat_map(|named| &named.machines).find(|machine| machine.id.name() == name).map(|machine| &machine.upkeep);
        let applied = self.outputs::<Runtime>(&runtime).and_then(|prepared| prepared.firewall.as_ref());
        let recorded = self.record(&runtime).into_iter().flat_map(Record::requests).filter_map(|request| request.work_of::<Runtime>()?.upkeep.as_ref()).collect_vec();
        Managed {
            firewall: declared.is_some_and(|held| held.firewall) || applied.is_some_and(|policy| *policy != Policy::NONE) || recorded.iter().any(|upkeep| upkeep.firewall),
            profile: declared.is_some_and(|held| !held.sysctls.is_empty()) || !recorded.is_empty(),
            applied,
        }
    }

    pub(crate) fn firewall_owners(&self, project: &Project, machine: &Name) -> Vec<Uuid> {
        let host = self.managed(machine).tracks_firewall().then(|| ownership::owner(project));
        host.into_iter().chain(self.copy_rules(machine).map(|(_, rules)| rules.owner)).collect()
    }

    fn rules_owner(&self, project: &Project, rules: Rules<'_>, machine: &Name) -> Uuid {
        let project = ownership::owner(project);
        let Rules::Copies(process) = rules else { return project };
        let recorded = self.copy_rules(machine).find(|(known, _)| *known == process).map(|(_, rules)| rules.owner);
        recorded.unwrap_or_else(|| unused_owner(project, process, &self.copy_rules(machine).map(|(_, rules)| rules.owner).collect()))
    }

    fn rules(&self, rules: Rules<'_>, machine: &Name) -> &Policy {
        let recorded = match rules {
            Rules::Host => self.managed(machine).applied,
            Rules::Copies(process) => self.installed_rules(process).find(|(on, _)| on.name() == machine).map(|(_, rules)| &rules.policy),
        };
        recorded.unwrap_or(const { &Policy::NONE })
    }

    pub(crate) fn copy_rules(&self, machine: &Name) -> impl Iterator<Item = (&Address, &InstalledRules)> {
        self.firewalls.keys().filter_map(move |process| Some((process, self.installed_rules(process).find(|(on, _)| on.name() == machine)?.1)))
    }

    pub(crate) fn installed_rules(&self, process: &Address) -> impl Iterator<Item = (&Id<{ Kind::Machine }>, &InstalledRules)> {
        self.firewalls.get(process).into_iter().flatten().filter(|(machine, rules)| self.hosts.get(*machine) == Some(&rules.host_key))
    }
}

fn unused_owner(namespace: Uuid, process: &Address, taken: &BTreeSet<Uuid>) -> Uuid {
    let owner = Uuid::new_v5(&namespace, process.to_string().as_bytes());
    if taken.contains(&owner) { unused_owner(owner, process, taken) } else { owner }
}

fn recorded<'state>(state: &'state Snapshot, name: &Name) -> Option<&'state HostUpkeep> { state.work_of::<Runtime>(&Address::from(StepKind::Runtime(name)))?.upkeep.as_ref() }

fn settings(values: &BTreeMap<KernelSetting, KernelValue>) -> BTreeMap<&str, String> { values.iter().map(|(key, value)| (key.as_ref(), value.to_string())).collect() }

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
    pub(crate) fn host_policy(&self, machine: &Machine, ssh: NonZero<u16>) -> Policy {
        let named = self.environment;
        let host = machine.upkeep.firewall.then(|| {
            let (admissions, forwarded) = self.state.node_admissions(&machine.id);
            let ingress = named.public_ingress(&self.placement.routes).filter(|ingress| ingress.machines().any(|entrance| *entrance == machine.id));
            let networks = named.subnets_for(&machine.id).map(|(network, _)| network).collect_vec();
            let declared = networks.iter().copied().map(Some).chain(networks.is_empty().then_some(None));
            let declared = declared.flat_map(|network| named.operator_ranges(network).iter().map(IpNet::trunc));
            let is_private = machine.server().is_some_and(|login| login.private == Some(true));
            let operators = declared.chain(self.ranges(&machine.id).filter(|_| is_private)).map(|range| Admission::new(range, Protocol::Tcp, ssh));
            HostPolicy {
                ssh: [ssh].into(),
                public: ingress.into_iter().flat_map(Ingress::ports).filter_map(NonZero::new).collect(),
                admissions: chain!(operators, self.state.admissions(&machine.id), admissions).collect(),
                forwarded,
            }
        });
        Policy { published: self.published(&machine.id), host }
    }
}

impl Claimed<'_> {
    pub(crate) async fn rule_host(&self, connectivity: &Connectivity<'_>, machine: &Machine, (connection, facts): (&Client, &Facts), change: Change) -> Result<Policy, DeploymentError> {
        let (policy, host) = (connectivity.host_policy(machine, facts.ssh_port(connection.config().port)), connection.clone().into());
        self.rule(Rules::Host, machine, &host, change, &policy).await
    }

    pub(crate) async fn rule_copies(
        &self,
        connectivity: &Connectivity<'_>,
        process: &Address,
        change: Change,
        includes: impl Fn(&Id<{ Kind::Machine }>) -> bool,
    ) -> Vec<(ComputeTarget, DeploymentError)> {
        let machines = connectivity.unruled(process, change).into_iter().filter(includes).collect();
        self.install_copies(connectivity, process, change, &machines).await
    }

    pub(crate) async fn install_copies(&self, connectivity: &Connectivity<'_>, process: &Address, change: Change, machines: &BTreeSet<Id<{ Kind::Machine }>>) -> Vec<(ComputeTarget, DeploymentError)> {
        let state = connectivity.state;
        let declared = machines.iter().filter_map(|machine| self.declared_machine(machine, state));
        let ruling = declared.filter(|machine| state.availability(machine).retains_work()).map(async |machine| {
            let (on, policy) = (ComputeTarget::from(machine.id.clone()), connectivity.copy_policy(process, &machine.id));
            let ruled = match self.client(machine, state).await {
                Ok(connection) => self.install(Rules::Copies(process), machine, &connection.into(), change, &policy).await,
                Err(source) => Err(unreached(&on, source)),
            };
            Some((on, ruled.err()?))
        });
        join_all(ruling).await.into_iter().flatten().collect()
    }

    pub(crate) async fn admit_peers(&self, machine: &Machine, host: &zirbana_machine::Machine, admissions: BTreeSet<Admission>, forwarded: BTreeSet<Forwarding>) -> Result<(), DeploymentError> {
        let Some(_) = &self.state().rules(Rules::Host, machine.id.name()).host else { return Ok(()) };
        let peers = HostPolicy { admissions, forwarded, ..HostPolicy::default() };
        self.rule(Rules::Host, machine, host, Change::Open, &Policy { host: Some(peers), ..Policy::NONE }).await.map(drop)
    }

    pub(crate) async fn rule(&self, rules: Rules<'_>, machine: &Machine, host: &zirbana_machine::Machine, change: Change, policy: &Policy) -> Result<Policy, DeploymentError> {
        let applied = self.state().rules(rules, machine.id.name()).clone();
        if change.apply(&applied, policy) == applied { Ok(applied) } else { self.install(rules, machine, host, change, policy).await }
    }

    pub(crate) async fn install(&self, rules: Rules<'_>, machine: &Machine, host: &zirbana_machine::Machine, change: Change, policy: &Policy) -> Result<Policy, DeploymentError> {
        let runtime = Address::from(StepKind::Runtime(machine.id.name()));
        let (state, name) = (self.state(), machine.id.name());
        let (policy, owner) = (change.apply(state.rules(rules, name), policy), state.rules_owner(&self.project, rules, name));
        self.claim.admit().await?;
        let policy = Firewall { machine: host, owner }.reconcile(change, &policy, operation_timeout(&runtime)).await?;
        match rules {
            Rules::Host => {
                let recording = self.claim.record(&runtime, |record| {
                    if let Some(work::Outputs::Runtime(prepared)) = record.outputs_mut().map(|outputs| &mut outputs.values) {
                        prepared.firewall = Some(policy.clone());
                    }
                });
                recording.await?;
            }
            Rules::Copies(process) => {
                let recording = self.claim.update(|Snapshot { firewalls, hosts, .. }| {
                    let machines = firewalls.entry(process.clone()).or_default();
                    machines.extend(hosts.get(&machine.id).map(|host_key| (machine.id.clone(), InstalledRules { owner, host_key: host_key.clone(), policy: policy.clone() })));
                    machines.retain(|machine, rules| rules.policy != Policy::NONE && hosts.get(machine) == Some(&rules.host_key));
                    firewalls.retain(|_, machines| !machines.is_empty());
                    Ok::<_, DeploymentError>(())
                });
                recording.await?;
            }
        }
        Ok(policy)
    }
}

impl Connectivity<'_> {
    pub(crate) fn unruled(&self, process: &Address, change: Change) -> BTreeSet<Id<{ Kind::Machine }>> {
        let has_copies = change == Change::Set || self.state.replicas.contains_key(process);
        let is_unruled = |machine: &Id<{ Kind::Machine }>| {
            let current = self.state.rules(Rules::Copies(process), machine.name());
            change.apply(current, &self.copy_policy(process, machine)) != *current
        };
        self.reached(process).into_iter().filter(|machine| has_copies && is_unruled(machine)).collect()
    }

    fn copy_policy(&self, process: &Address, machine: &Id<{ Kind::Machine }>) -> Policy { Policy { published: self.published_by(process, machine), host: None } }
}
