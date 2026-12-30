use core::{iter, net::IpAddr, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::{error::Report, path::Path};

use futures::future::{OptionFuture, join_all};
use ipnet::IpNet;
use itertools::Itertools;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::machine::{
    Machine,
    upkeep::{KernelSetting, KernelValue, Maintenance, Upkeep},
};
use zirbana::names::{Name, PrivateText};
use zirbana::network::Mesh;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Segment};
use zirbana::route::{Ingress, Visibility};
use zirbana_docker::Project;
use zirbana_firewall::{Admission, Change, Firewall, FirewallError, Forwarding, HostPolicy, Installed, Manager, Policy};
use zirbana_machine::files::{Content, Node};
use zirbana_machine::sysctl;
use zirbana_provisioning::record::Record;
use zirbana_ssh::Client;

use crate::changes::comparison::{Field, Reading, private_readings};
use crate::changes::observation::{ObservedState, ResourceObservation};
use crate::clusters::k3s;
use crate::host::ownership;
use crate::machines::connections::{Connections, unreached};
use crate::machines::hosts::Facts;
use crate::network::connectivity::Connectivity;
use crate::state::work::machines::{HostFile, HostUpkeep, InstalledRules, Runtime};
use crate::state::work::{self, Resource};
use crate::state::{Claim, Snapshot};
use crate::{DeploymentError, changes};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Managed {
    pub(crate) firewall: bool,
    pub(crate) profile: bool,
    pub(crate) applied: Option<BTreeSet<Policy>>,
    pub(crate) copies: BTreeMap<Address, BTreeSet<Policy>>,
}

impl Managed {
    pub(crate) const fn tracks_firewall(&self) -> bool { self.firewall || self.applied.is_some() }

    pub(crate) fn guards_host(&self) -> bool { self.applied.iter().flatten().any(|policy| policy.host.is_some()) }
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
    pub(crate) async fn read(connection: &Client, project: &Project, (named, machine): (&Environment, &Machine), state: &Snapshot) -> Self {
        let (host, owner, name) = (zirbana_machine::Machine::from(connection.clone()), ownership::owner(project).simple().to_string(), machine.id.name());
        let (declared, recorded, managed) = (HostUpkeep::new(&machine.upkeep, None), recorded(state, name), managed(state, name));

        // --- [READINGS]

        let packages = declared.packages.iter().merge(recorded.into_iter().flat_map(|prior| &prior.packages)).dedup().map(AsRef::as_ref).collect_vec();
        let paths = || declared.files.keys().merge(recorded.into_iter().flat_map(|prior| prior.files.keys())).dedup();
        let keys = || declared.sysctls.keys().merge(recorded.into_iter().flat_map(|prior| prior.sysctls.keys())).dedup();
        let has_profile = !declared.sysctls.is_empty() || managed.profile;
        let is_shared = named.machines.len() > 1 || !named.grants.is_empty() || state.leases().next().is_some();
        let has_private_routes = named.routes.iter().any(|route| route.visibility == Visibility::Private) && named.ingress.iter().flat_map(Ingress::machines).any(|entrance| *entrance == machine.id);
        let has_rules = is_shared || has_private_routes || declared.firewall || managed.tracks_firewall() || !managed.copies.is_empty();
        let root = host.root();
        let (installed, files, kernel, firewall, manager) = tokio::join!(
            host.installed_packages(&packages),
            root.observe::<[u8; 32]>(paths().map(|path| Path::new(path.as_ref()))),
            OptionFuture::from(has_profile.then(|| sysctl::observe(&host, &owner, keys().map(AsRef::as_ref)))),
            OptionFuture::from(has_rules.then(|| Firewall::observe(&host))),
            OptionFuture::from(declared.firewall.then(|| Manager::active(&host))),
        );
        let (kernel, manager) = (kernel.transpose(), manager.transpose());
        let unread = [installed.as_ref().err(), files.as_ref().err(), kernel.as_ref().err(), manager.as_ref().err()].into_iter().flatten().map(|error| Report::new(error).to_string()).collect();
        let (installed, files, kernel) = (installed.as_ref().ok(), files.as_ref().ok(), kernel.as_ref().ok().and_then(Option::as_ref));

        // --- [COMPARISON]

        let packages = packages.into_iter().filter_map(|package| {
            let stated = declared.packages.contains(package).then_some(Value::Bool(true)).into();
            let former = recorded.filter(|prior| prior.packages.contains(package)).map(|_| true);
            Field::compared(format!("upkeep.packages.{package}"), [stated, Reading::known(former), Reading::known(installed.map(|installed| installed.contains(package)))])
        });
        let missing = files.map_or(Reading::Unknown, |_| Reading::Absent);
        let files = paths().flat_map(|path| {
            let (stated, former) = (declared.files.get(path), recorded.and_then(|prior| prior.files.get(path)));
            let present = files.and_then(|files| match files.get(Path::new(path.as_ref()))? {
                Node::File(file) => Some(file),
                Node::Folder | Node::Link { .. } | Node::Other => None,
            });
            let mode = present.map_or_else(|| missing.clone(), |file| Value::from(format!("{:04o}", file.mode)).into());
            let modes = [stated.map(|file| json!(file.mode)).into(), Reading::known(former.map(|file| &file.mode)), mode];
            let digest = present.map(|file| PrivateText::from(hex::encode(file.content)));
            let contents = private_readings(stated.map(|file| &file.sha256), former.map(|file| &file.sha256), Reading::Unknown, digest.as_ref(), missing.clone());
            [Field::compared(format!("upkeep.files.{path}.mode"), modes), Field::compared(format!("upkeep.files.{path}.content"), contents)].into_iter().flatten()
        });
        let settings = keys().filter_map(|key| {
            let text = |setting: &KernelValue| Value::String(setting.as_ref().split_ascii_whitespace().join(" ")).into();
            let stated = declared.sysctls.get(key).map_or(Reading::Absent, text);
            let former = recorded.and_then(|prior| prior.sysctls.get(key)).map_or(Reading::Unknown, text);
            let live = kernel.map_or(Reading::Unknown, |kernel| kernel.live.get::<str>(key.as_ref()).cloned().map(Value::String).into());
            Field::compared(format!("upkeep.sysctls.{key}"), [stated, former, live])
        });
        let [stated, former] = [Some(&declared), recorded].map(|upkeep| upkeep.and_then(|upkeep| sysctl::profile(&self::settings(&upkeep.sysctls))));
        let [lost, absent] = [recorded.map(|_| ()), kernel.map(|_| ())].map(|known| known.map_or(Reading::Unknown, |()| Reading::Absent));
        let profile = private_readings(stated.as_ref(), former.as_ref(), lost, kernel.and_then(|kernel| kernel.profile.as_ref()), absent);
        let fields = packages.chain(files).chain(settings).chain(Field::compared("upkeep.sysctlProfile", profile)).collect();
        Self { fields, unread, firewall, manager: manager.ok().flatten().flatten() }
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
    pub(crate) project: &'plan Project,
    pub(crate) mesh: Option<&'plan Mesh>,
    pub(crate) state: &'plan Snapshot,
    pub(crate) connectivity: Option<&'plan Connectivity<'plan>>,
}

impl HostReview<'_> {
    pub(crate) fn observation(&self, machine: &Machine, host: Option<(&Client, &Facts, &HostSettings)>) -> Option<ResourceObservation> {
        let Self { state, connectivity, .. } = *self;
        let (name, managed) = (machine.id.name(), managed(state, machine.id.name()));
        let runtime = changes::machine_address(name, Some(Segment::Runtime));
        let Some((connection, facts, settings)) = host else {
            let is_managed = managed.profile || managed.tracks_firewall();
            let is_published = connectivity.is_some_and(|connectivity| !connectivity.published(&machine.id).is_empty());
            let has_settings = is_managed || !machine.upkeep.is_empty() || !managed.copies.is_empty() || is_published;
            let is_unread = has_settings && (is_managed || state.record(&runtime).is_some());
            return is_unread.then(|| ObservedState::Unread("its upkeep configuration could not be read without an SSH connection".to_owned()).into());
        };
        let engine = state.outputs::<Runtime>(&runtime).and_then(|prepared| prepared.engine.as_deref());
        let engine = engine.or_else(|| state.work(&runtime).and_then(Runtime::work)?.engine.id());
        let identity = [
            Field::compared("hostKey", [Reading::Unknown, Reading::known(state.hosts.get(name)), Reading::known(connection.host_key().to_openssh().ok())]),
            Field::compared("engine", [Reading::Unknown, Reading::known(engine), Reading::known(facts.engine())]),
        ];
        let desired = connectivity.and_then(|connectivity| policy(machine, connectivity, facts.ssh_port(connection.port())));
        let (rules, unruled) = self.rules(machine, settings, desired.as_ref(), &managed);
        let is_unaddressed = machine.upkeep.firewall && connectivity.is_some() && facts.addresses().is_none();
        let unaddressed = is_unaddressed.then(|| "host addresses for the firewall policy could not be read".to_owned());
        let unread = settings.unread.iter().cloned().chain(unruled).chain(unaddressed).join("; ");
        let fields = identity.into_iter().flatten().chain(settings.fields.iter().cloned()).chain(rules).collect();
        let state = Some(unread).filter(|reasons| !reasons.is_empty()).map_or(ObservedState::Current, ObservedState::Unread);
        Some(ResourceObservation { fields: BTreeMap::from([(None, fields)]), ..state.into() })
    }

    fn rules(&self, machine: &Machine, settings: &HostSettings, desired: Option<&Policy>, managed: &Managed) -> (Vec<Field>, Vec<String>) {
        let owner = ownership::owner(self.project);
        let is_expected = machine.upkeep.firewall || desired.is_some();
        let was_expected = recorded(self.state, machine.id.name()).is_some_and(|prior| prior.firewall);
        let is_managed = is_expected || managed.tracks_firewall();
        let reading = settings.firewall.as_ref().filter(|_| is_managed || !managed.copies.is_empty());
        let host = reading.and_then(|reading| reading.as_ref().ok()).map(Option::as_ref);

        // --- [POLICIES]

        let enabled = |policies: &BTreeSet<Policy>| !policies.is_empty();
        let shown = |policies: Option<&BTreeSet<Policy>>| policies.map_or(Reading::Unknown, |policies| enabled(policies).then(|| json!(policies)).into());
        let applied = managed.applied.as_ref().filter(|policies| !was_expected || enabled(policies));
        let own = host.filter(|_| is_managed).map(|installed| installed.and_then(|installed| Some((installed.owners.policies(owner)?, &installed.ruleset))));
        let observed = own.map(|own| own.map_or(const { &BTreeSet::new() }, |(policies, _)| policies));
        let declared = match desired {
            Some(policy) => json!([policy]).into(),
            None if is_expected => Reading::Unknown,
            None => Reading::Absent,
        };
        let copies = managed.copies.iter().filter_map(|(process, policies)| {
            let observed = host?.and_then(|installed| installed.owners.policies(process_owner(owner, process)));
            Field::compared(format!("upkeep.firewall.{process}"), [Reading::Unknown, json!(policies).into(), observed.map(|policies| json!(policies)).into()])
        });

        // --- [RULESET]

        let ruleset = own.flatten().map(|(_, ruleset)| ruleset);
        let (expected, kept) = (is_expected.then_some(true), applied.filter(|policies| enabled(policies)).map(|_| true));
        let state = |field: &str, present: Option<bool>| Field::compared(field, [Reading::known(expected), Reading::known(kept), Reading::known(present)]);
        let deviations = |field: &str, rules: Option<Value>| {
            let none = |expected: Option<bool>| Reading::known(expected.map(|_| json!([])));
            Field::compared(field, [none(expected), none(kept), Reading::known(rules)])
        };
        let admitted = ruleset.filter(|_| !matches!(self.mesh, Some(Mesh::Netbird(_))));
        let fields = [
            Field::compared("upkeep.firewall.enabled", [json!(is_expected).into(), Reading::known(applied.map(enabled)), Reading::known(observed.map(enabled))]),
            Field::compared("upkeep.firewall.policy", [declared, shown(applied), shown(observed)]),
            state("upkeep.firewall.savedRules", ruleset.map(|ruleset| ruleset.is_saved)),
            state("upkeep.firewall.bootUnit", ruleset.map(|ruleset| ruleset.is_enabled)),
            deviations("upkeep.firewall.missingRules", ruleset.map(|ruleset| json!(ruleset.difference.missing))),
            deviations("upkeep.firewall.foreignRules", ruleset.map(|ruleset| json!(ruleset.difference.foreign))),
            deviations("upkeep.firewall.admittedInterfaces", admitted.map(|ruleset| json!(ruleset.admitted))),
        ];
        let failed = reading.and_then(|reading| reading.as_ref().err()).map(|error| Report::new(error).to_string());
        let unrecorded = (was_expected && applied.is_none()).then(|| "the policy that `apply` recorded for its firewall is missing".to_owned());
        (fields.into_iter().flatten().chain(copies).collect(), failed.into_iter().chain(unrecorded).collect())
    }

    pub(crate) fn refusals<'host>(&self, machine: &'host Machine, (connection, facts, settings): (&Client, &Facts, &HostSettings), is_whole: bool) -> Vec<FirewallRefusal<'host>> {
        let desired = self.connectivity.and_then(|connectivity| policy(machine, connectivity, facts.ssh_port(connection.port())));
        let applied = managed(self.state, machine.id.name()).applied.unwrap_or_default();
        let change = match (&desired, is_whole) {
            (Some(policy), true) if applied.iter().ne([policy]) => Change::Set(policy),
            (Some(policy), false) if !applied.contains(policy) => Change::Open(policy),
            (Some(_) | None, _) => return Vec::new(),
        };
        let managed = settings.manager.map(|manager| FirewallRefusal::Managed { machine: &machine.id, manager });
        let excluded = || {
            let (caller, target) = facts.login?;
            let owners = settings.firewall.as_ref()?.as_ref().ok()?.as_ref().map_or_default(|installed| installed.owners.clone());
            let is_admitted = owners.with(ownership::owner(self.project), change).admits(caller.ip(), target.port());
            (!is_admitted).then(|| FirewallRefusal::Excluded { machine: &machine.id, caller: caller.ip() })
        };
        managed.into_iter().chain(excluded()).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RECONCILIATION]

pub(crate) fn managed(state: &Snapshot, name: &Name) -> Managed {
    let runtime = changes::machine_address(name, Some(Segment::Runtime));
    let declared = state.declared.iter().flat_map(|named| &named.machines).find(|machine| machine.id.name() == name).map(|machine| &machine.upkeep);
    let applied = state.outputs::<Runtime>(&runtime).and_then(|prepared| prepared.firewall.clone());
    let recorded = state.record(&runtime).into_iter().flat_map(Record::requests).filter_map(|request| Runtime::work(&request.work)?.upkeep.as_ref()).collect_vec();
    let copies = state.firewalls.keys().filter_map(|process| Some((process.clone(), state.installed_rules(process).find(|(on, _)| on.name() == name)?.1.clone())));
    Managed {
        firewall: declared.is_some_and(|held| held.firewall) || applied.as_ref().is_some_and(|policies| !policies.is_empty()) || recorded.iter().any(|upkeep| upkeep.firewall),
        profile: declared.is_some_and(|held| !held.sysctls.is_empty()) || !recorded.is_empty(),
        applied,
        copies: copies.collect(),
    }
}

fn recorded<'state>(state: &'state Snapshot, name: &Name) -> Option<&'state HostUpkeep> { state.work(&changes::machine_address(name, Some(Segment::Runtime))).and_then(Runtime::work)?.upkeep.as_ref() }

fn settings(values: &BTreeMap<KernelSetting, KernelValue>) -> BTreeMap<&str, String> { values.iter().map(|(key, value)| (key.as_ref(), value.to_string())).collect() }

pub(crate) async fn place(connection: &Client, wanted: &Upkeep, project: &Project, within: Duration) -> Result<(), DeploymentError> {
    let machine = zirbana_machine::Machine::from(connection.clone());
    let packages = wanted.packages.iter().map(AsRef::as_ref).collect_vec();
    machine.ensure_packages(&packages, within).await?;
    let files = wanted.files.iter().map(|(path, file)| (Path::new(path.as_ref()), Content::file(file.content.as_bytes(), file.mode.bits())));
    machine.root().place(files).await?;
    let owner = ownership::owner(project).simple().to_string();
    sysctl::reconcile(&machine, &owner, &settings(&wanted.sysctls)).await?;
    Ok(())
}

// --- [FIREWALL]

pub(crate) fn policy(machine: &Machine, connectivity: &Connectivity<'_>, ssh: NonZero<u16>) -> Option<Policy> {
    let named = connectivity.environment;
    let host = machine.upkeep.firewall.then(|| {
        let (admissions, forwarded) = k3s::admitted(connectivity.state, &machine.id);
        let ingress = named.public_ingress(&connectivity.placement.routes).filter(|ingress| ingress.machines().any(|entrance| *entrance == machine.id));
        let networks = named.subnets_for(&machine.id).map(|(network, _)| network).collect_vec();
        let declared = networks.iter().copied().map(Some).chain(networks.is_empty().then_some(None));
        let declared = declared.flat_map(|network| named.operator_ranges(network).iter().map(IpNet::trunc));
        let is_private = machine.server().is_some_and(|login| login.private == Some(true));
        HostPolicy {
            ssh,
            operators: declared.chain(connectivity.ranges(&machine.id).filter(|_| is_private)).collect(),
            public: ingress.into_iter().flat_map(Ingress::ports).filter_map(NonZero::new).collect(),
            admissions: &connectivity.state.admissions(&machine.id) | &admissions,
            forwarded,
        }
    });
    Some(Policy { published: connectivity.published(&machine.id), host }).filter(|policy| *policy != Policy::default())
}

pub(crate) async fn open_firewall(claim: &Claim, connectivity: &Connectivity<'_>, machine: &Machine, (connection, facts): (&Client, &Facts)) -> Result<Option<BTreeSet<Policy>>, DeploymentError> {
    let applied = managed(connectivity.state, machine.id.name()).applied.unwrap_or_default();
    let unopened = policy(machine, connectivity, facts.ssh_port(connection.port())).filter(|policy| !applied.contains(policy));
    let opening = unopened.as_ref().map(|policy| install(claim, connectivity.project, (machine, connection), Change::Open(policy)));
    OptionFuture::from(opening).await.transpose()
}

pub(crate) async fn admit(
    claim: &Claim,
    project: &Project,
    (admissions, forwarded): &(BTreeSet<Admission>, BTreeSet<Forwarding>),
    (machine, connection): (&Machine, &Client),
) -> Result<(), DeploymentError> {
    let applied = managed(&claim.state(), machine.id.name()).applied.unwrap_or_default();
    let hosts = || applied.iter().filter_map(|policy| policy.host.as_ref());
    let (open, passed) = (hosts().flat_map(|host| &host.admissions).cloned().collect::<BTreeSet<_>>(), hosts().flat_map(|host| &host.forwarded).copied().collect::<BTreeSet<_>>());
    let is_open = admissions.is_subset(&open) && forwarded.is_subset(&passed);
    let closed = applied.iter().filter(|_| !is_open).find_map(|policy| Some((policy, policy.host.as_ref()?)));
    let widened = closed.map(|(policy, host)| {
        let host = HostPolicy { admissions: &host.admissions | admissions, forwarded: &host.forwarded | forwarded, ..host.clone() };
        Policy { host: Some(host), ..policy.clone() }
    });
    let opening = widened.as_ref().map(|policy| install(claim, project, (machine, connection), Change::Open(policy)));
    OptionFuture::from(opening).await.transpose().map(drop)
}

pub(crate) async fn publish(claim: &Claim, connectivity: &Connectivity<'_>, (machine, connection): (&Machine, &Client)) -> Result<(), DeploymentError> {
    let applied = managed(&claim.state(), machine.id.name()).applied.unwrap_or_default();
    let published = connectivity.published(&machine.id);
    let is_open = applied.iter().any(|policy| published.is_subset(&policy.published));
    let widened = Policy { published, host: applied.iter().find_map(|policy| policy.host.clone()) };
    let opening = (!is_open).then(|| install(claim, connectivity.project, (machine, connection), Change::Open(&widened)));
    OptionFuture::from(opening).await.transpose().map(drop)
}

pub(crate) async fn settle_firewall(claim: &Claim, connectivity: &Connectivity<'_>, machine: &Machine, (connection, facts): (&Client, &Facts)) -> Result<(), DeploymentError> {
    let policy = policy(machine, connectivity, facts.ssh_port(connection.port()));
    let applied = managed(connectivity.state, machine.id.name()).applied.unwrap_or_default();
    let settling = applied.iter().ne(&policy).then(|| install(claim, connectivity.project, (machine, connection), policy.as_ref().map_or(Change::Remove, Change::Set)));
    OptionFuture::from(settling).await.transpose().map(drop)
}

async fn install(claim: &Claim, project: &Project, (machine, connection): (&Machine, &Client), change: Change<'_>) -> Result<BTreeSet<Policy>, DeploymentError> {
    let address = changes::machine_address(machine.id.name(), Some(Segment::Runtime));
    let policies = reconcile(claim, ownership::owner(project), (machine, connection), change).await?;
    let recording = claim.record(&address, |record| {
        if let Some(work::Outputs::Runtime(prepared)) = record.outputs_mut().map(|outputs| &mut outputs.values) {
            prepared.firewall = Some(policies.clone());
        }
    });
    recording.await?;
    Ok(policies)
}

async fn reconcile(claim: &Claim, owner: Uuid, (machine, connection): (&Machine, &Client), change: Change<'_>) -> Result<BTreeSet<Policy>, DeploymentError> {
    let (address, target) = (changes::machine_address(machine.id.name(), Some(Segment::Runtime)), connection.clone().into());
    claim.admit().await?;
    Ok(Firewall { machine: &target, owner }.reconcile(change, changes::operation_timeout(&address)).await?)
}

pub(crate) fn firewall_owners(state: &Snapshot, project: &Project, machine: &Name) -> Vec<Uuid> {
    let (owner, managed) = (ownership::owner(project), managed(state, machine));
    managed.tracks_firewall().then_some(owner).into_iter().chain(managed.copies.keys().map(|process| process_owner(owner, process))).collect()
}

// --- [COPIES]

pub(crate) async fn rule(
    (connections, claim, connectivity): (&Connections<'_>, &Claim, &Connectivity<'_>),
    (process, machines): (&Address, &BTreeSet<Id<{ Kind::Machine }>>),
    change: impl AsyncFn(&Claim, &Connectivity<'_>, &Address, (&Machine, &Client)) -> Result<(), DeploymentError>,
) -> Vec<(ComputeTarget, DeploymentError)> {
    let Connectivity { state, environment, .. } = *connectivity;
    let declared = iter::chain(&environment.machines, state.declared.iter().flat_map(|named| &named.machines)).unique_by(|machine| &machine.id);
    let ruling = declared.filter(|machine| machines.contains(&machine.id) && state.availability(machine).retains_work()).map(async |machine| {
        let on = ComputeTarget::from(machine.id.clone());
        let ruled = match connections.client(machine, state).await {
            Ok(connection) => change(claim, connectivity, process, (machine, &connection)).await,
            Err(source) => Err(unreached(&on, source)),
        };
        Some((on, ruled.err()?))
    });
    join_all(ruling).await.into_iter().flatten().collect()
}

pub(crate) fn unopened(connectivity: &Connectivity<'_>, process: &Address) -> BTreeSet<Id<{ Kind::Machine }>> {
    let is_unopened = |machine: &Id<{ Kind::Machine }>| rules(connectivity, process, machine).is_some_and(|rules| !installed(connectivity.state, process, machine).contains(&rules));
    connectivity.reached(process).into_iter().filter(|machine| connectivity.state.replicas.contains_key(process) && is_unopened(machine)).collect()
}

pub(crate) fn unsettled(connectivity: &Connectivity<'_>, process: &Address) -> BTreeSet<Id<{ Kind::Machine }>> {
    connectivity.reached(process).into_iter().filter(|machine| installed(connectivity.state, process, machine).iter().ne(&rules(connectivity, process, machine))).collect()
}

pub(crate) async fn open_copies(claim: &Claim, connectivity: &Connectivity<'_>, process: &Address, (machine, connection): (&Machine, &Client)) -> Result<(), DeploymentError> {
    let rules = rules(connectivity, process, &machine.id).filter(|rules| !installed(connectivity.state, process, &machine.id).contains(rules));
    let opening = rules.as_ref().map(|rules| install_copies(claim, connectivity.project, process, (machine, connection), Change::Open(rules)));
    OptionFuture::from(opening).await.unwrap_or(Ok(()))
}

pub(crate) async fn settle_copies(claim: &Claim, connectivity: &Connectivity<'_>, process: &Address, (machine, connection): (&Machine, &Client)) -> Result<(), DeploymentError> {
    let rules = rules(connectivity, process, &machine.id);
    let change = rules.as_ref().map_or(Change::Remove, Change::Set);
    let settling = installed(connectivity.state, process, &machine.id).iter().ne(&rules).then(|| install_copies(claim, connectivity.project, process, (machine, connection), change));
    OptionFuture::from(settling).await.unwrap_or(Ok(()))
}

pub(crate) async fn withdraw_copies(claim: &Claim, project: &Project, process: &Address, host: (&Machine, &Client)) -> Result<(), DeploymentError> {
    install_copies(claim, project, process, host, Change::Remove).await
}

fn rules(connectivity: &Connectivity<'_>, process: &Address, machine: &Id<{ Kind::Machine }>) -> Option<Policy> {
    let published = &connectivity.published_by(process, machine) | &connectivity.node_ports(process, machine);
    Some(Policy { published, host: None }).filter(|rules| *rules != Policy::default())
}

fn installed(state: &Snapshot, process: &Address, machine: &Id<{ Kind::Machine }>) -> BTreeSet<Policy> {
    state.installed_rules(process).find(|(on, _)| *on == machine).map_or_default(|(_, policies)| policies.clone())
}

fn process_owner(project: Uuid, process: &Address) -> Uuid { Uuid::new_v5(&project, process.to_string().as_bytes()) }

async fn install_copies(claim: &Claim, project: &Project, process: &Address, (machine, connection): (&Machine, &Client), change: Change<'_>) -> Result<(), DeploymentError> {
    let policies = reconcile(claim, process_owner(ownership::owner(project), process), (machine, connection), change).await?;
    let recording = claim.update(|next| {
        let Snapshot { firewalls, hosts, .. } = next;
        let machines = firewalls.entry(process.clone()).or_default();
        machines.extend(hosts.get(&machine.id).map(|host_key| (machine.id.clone(), InstalledRules { host_key: host_key.clone(), policies })));
        machines.retain(|machine, rules| !rules.policies.is_empty() && hosts.get(machine) == Some(&rules.host_key));
        firewalls.retain(|_, machines| !machines.is_empty());
        Ok::<_, DeploymentError>(())
    });
    recording.await
}

impl Snapshot {
    pub(crate) fn installed_rules(&self, process: &Address) -> impl Iterator<Item = (&Id<{ Kind::Machine }>, &BTreeSet<Policy>)> {
        let installed = self.firewalls.get(process).into_iter().flatten().filter(|(machine, rules)| self.hosts.get(*machine) == Some(&rules.host_key));
        installed.map(|(machine, rules)| (machine, &rules.policies))
    }
}
