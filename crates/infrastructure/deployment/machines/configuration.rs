use core::{iter, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use futures::future::OptionFuture;
use ipnet::IpNet;
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use serde_with::{base64::Base64, serde_as};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::file::{FileMode, FilePath};
use zirbana::machine::{
    Machine,
    upkeep::{KernelSetting, KernelValue, Maintenance, Package, Upkeep},
};
use zirbana::names::Name;
use zirbana::reference::Segment;
use zirbana::route::{Addressed, Ingress, Visibility};
use zirbana_docker::Project;
use zirbana_machine::commands::Privilege;
use zirbana_machine::files::{Content, Node};
use zirbana_machine::{MachineError, firewall, sysctl};
use zirbana_provisioning::record::Record;
use zirbana_ssh::Client;

use crate::changes::comparison::{Field, Reading, private_readings};
use crate::host::ownership;
use crate::machines::servers::unsupported;
use crate::network::ingress;
use crate::plan::inventory::{Inventory, demand, ssh};
use crate::state::Snapshot;
use crate::{DeploymentError, changes};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const FIREWALL: &str = "firewall";

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Managed {
    pub(crate) firewall: bool,
    pub(crate) profile: bool,
    pub(crate) applied: Option<BTreeSet<firewall::Policy>>,
}

impl Managed {
    pub(crate) const fn tracks_firewall(&self) -> bool { self.firewall || self.applied.is_some() }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Recorded<File = Fingerprint> {
    packages: BTreeSet<Package>,
    files: BTreeMap<FilePath, File>,
    sysctls: BTreeMap<KernelSetting, KernelValue>,
    firewall: bool,
    maintenance: Option<Maintenance>,
}

impl Recorded {
    pub(crate) fn new(upkeep: &Upkeep, maintenance: Option<Maintenance>) -> Self {
        let files = upkeep.files.iter().map(|(path, file)| (path.clone(), Fingerprint { mode: file.mode, sha256: Sha256::digest(file.content.as_bytes()).0 })).collect();
        Self { packages: upkeep.packages.clone(), files, sysctls: upkeep.sysctls.clone(), firewall: upkeep.firewall, maintenance }
    }
}

#[serde_as]
#[derive(Serialize, Deserialize)]
pub(crate) struct Fingerprint {
    mode: FileMode,
    #[serde_as(as = "Base64")]
    sha256: [u8; 32],
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Permissions {
    mode: FileMode,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RECONCILIATION]

pub(crate) fn managed(state: &Snapshot, name: &Name) -> Result<Managed, DeploymentError> {
    let runtime = changes::machine_address(name, Some(Segment::Runtime));
    let declared = state.declared.iter().flat_map(|named| &named.machines).find(|machine| machine.id.name() == name).map(|machine| &machine.upkeep);
    let applied = state.output::<BTreeSet<firewall::Policy>>(&runtime, FIREWALL)?;
    let prior = Managed {
        firewall: declared.is_some_and(|held| held.firewall) || applied.as_ref().is_some_and(|policies| !policies.is_empty()),
        profile: declared.is_some_and(|held| !held.sysctls.is_empty()),
        applied,
    };
    let requests = state.record(&runtime).into_iter().flat_map(Record::requests);
    requests.filter_map(|request| request.work.get("upkeep")).try_fold(prior, |held, work| {
        let firewall: bool = serde_path_to_error::deserialize(work.get(FIREWALL).unwrap_or(&Value::Null))?;
        Ok(Managed { firewall: held.firewall || firewall, profile: true, ..held })
    })
}

fn settings(values: &BTreeMap<KernelSetting, KernelValue>) -> BTreeMap<&str, String> { values.iter().map(|(key, value)| (key.as_ref(), value.to_string())).collect() }

pub(crate) async fn place(connection: &Client, wanted: &Upkeep, project: &Project, within: Duration) -> Result<(), DeploymentError> {
    let machine = zirbana_machine::Machine::from(connection.clone());
    let packages = wanted.packages.iter().map(AsRef::as_ref).collect_vec();
    machine.ensure_packages(&packages, within).await?;
    let files = wanted.files.iter().map(|(path, file)| (Path::new(path.as_ref()), Content::file(file.content.as_bytes(), file.mode.bits())));
    machine.place(files, Privilege::Root).await?;
    let owner = ownership::owner(project).simple().to_string();
    sysctl::reconcile(&machine, &owner, &settings(&wanted.sysctls)).await?;
    Ok(())
}

pub(crate) async fn require_firewall(machine: &zirbana_machine::Machine, owner: Uuid, state: &Snapshot, target: &Machine) -> Result<(), DeploymentError> {
    let runtime = changes::machine_address(target.id.name(), Some(Segment::Runtime));
    let is_managed = state.declared.iter().flat_map(|named| &named.machines).any(|host| host.id == target.id && host.upkeep.firewall);
    let prepared = state.record(&runtime).and_then(|record| record.current.as_ref()?.work.get("upkeep"));
    let prepared = prepared.map(serde_path_to_error::deserialize::<_, Recorded>).transpose()?;
    prepared.is_none_or(|upkeep| upkeep.firewall == is_managed).ok_or_else(|| unsupported(target, "its host firewall change has not finished deploying"))?;
    let applied = match state.output::<BTreeSet<firewall::Policy>>(&runtime, FIREWALL)? {
        None if !is_managed => return Ok(()),
        Some(policies) if policies.len() == usize::from(is_managed) => policies,
        None | Some(_) => return Err(unsupported(target, "its firewall has no settled policy for the applied configuration")),
    };
    let installed = firewall::observe(machine, owner).await?;
    let is_applied = installed.map_or(applied.is_empty(), |installed| installed.is_current() && installed.policies == applied);
    is_applied.ok_or_else(|| unsupported(target, "its installed firewall rules, boot service or active rules differ from the applied policy"))
}

// --- [DRIFT]

pub(crate) async fn observe(
    machine: &zirbana_machine::Machine,
    owner: Uuid,
    wanted: &Recorded,
    recorded: Option<&Recorded>,
    managed: Managed,
    desired_policy: Option<firewall::Policy>,
) -> (Vec<Field>, Vec<MachineError>) {
    let names = wanted.packages.iter().merge(recorded.into_iter().flat_map(|prior| &prior.packages)).dedup().map(AsRef::as_ref).collect_vec();
    let paths = || wanted.files.keys().merge(recorded.into_iter().flat_map(|prior| prior.files.keys())).dedup();
    let keys = || wanted.sysctls.keys().merge(recorded.into_iter().flat_map(|prior| prior.sysctls.keys())).dedup();
    let files = machine.observe::<[u8; 32]>(paths().map(|path| Path::new(path.as_ref())), Privilege::Root);
    let owner_name = owner.simple().to_string();
    let manages_profile = !wanted.sysctls.is_empty() || managed.profile;
    let sysctls = OptionFuture::from(manages_profile.then(|| sysctl::observe(machine, &owner_name, keys().map(AsRef::as_ref))));
    let recorded_firewall = recorded.is_some_and(|prior| prior.firewall);
    let manages_firewall = wanted.firewall || managed.tracks_firewall();
    let firewalls = OptionFuture::from(manages_firewall.then(|| firewall::observe(machine, owner)));
    let (installed, files, sysctls, firewalls) = tokio::join!(machine.installed_packages(&names), files, sysctls, firewalls);
    let sysctls = sysctls.transpose();
    let known = |present: Option<bool>| present.map_or(Reading::Unknown, |value| Value::Bool(value).into());
    let packages = names.into_iter().filter_map(|package| {
        let declared = wanted.packages.contains(package).then_some(Value::Bool(true)).into();
        let held = recorded.is_some_and(|prior| prior.packages.contains(package)).then_some(true);
        let present = installed.as_ref().ok().map(|actual| actual.contains(package));
        Field::compared(format!("upkeep.packages.{package}"), [declared, known(held), known(present)])
    });
    let missing_file = files.as_ref().map_or(Reading::Unknown, |_| Reading::Absent);
    let fingerprints = paths().flat_map(|path| {
        let stated = wanted.files.get(path);
        let held = recorded.and_then(|prior| prior.files.get(path));
        let now = files.as_ref().ok().and_then(|actual| match actual.get(Path::new(path.as_ref()))? {
            Node::File(file) => Some(file),
            Node::Folder | Node::Link { .. } | Node::Other => None,
        });
        let mode = now.map_or_else(|| missing_file.clone(), |file| Value::from(format!("{:04o}", file.mode)).into());
        let modes = [stated.map(|file| json!(file.mode)).into(), held.map_or(Reading::Unknown, |file| json!(file.mode).into()), mode];
        let fingerprint = now.map(|file| &file.content);
        let contents = private_readings(stated.map(|file| &file.sha256), held.map(|file| &file.sha256), Reading::Unknown, fingerprint, missing_file.clone());
        [Field::compared(format!("upkeep.files.{path}.mode"), modes), Field::compared(format!("upkeep.files.{path}.content"), contents)].into_iter().flatten()
    });
    let kernel_settings = sysctls.as_ref().ok().and_then(Option::as_ref);
    let kernel = keys().filter_map(|key| {
        let text = |setting: &KernelValue| Value::String(setting.as_ref().split_ascii_whitespace().join(" ")).into();
        let stated = wanted.sysctls.get(key).map_or(Reading::Absent, text);
        let before = recorded.and_then(|prior| prior.sysctls.get(key)).map_or(Reading::Unknown, text);
        let now = kernel_settings.map_or(Reading::Unknown, |seen| seen.live.get::<str>(key.as_ref()).cloned().map(Value::String).into());
        Field::compared(format!("upkeep.sysctls.{key}"), [stated, before, now])
    });
    let profile = {
        let actual = kernel_settings.and_then(|seen| seen.profile.as_ref());
        let desired = sysctl::profile(&settings(&wanted.sysctls));
        let before = recorded.and_then(|prior| sysctl::profile(&settings(&prior.sysctls)));
        let missing = recorded.map_or(Reading::Unknown, |_| Reading::Absent);
        let absent = kernel_settings.map_or(Reading::Unknown, |_| Reading::Absent);
        Field::compared("upkeep.sysctlProfile", private_readings(desired.as_ref(), before.as_ref(), missing, actual, absent))
    };
    let declared = match desired_policy {
        Some(rule) => json!([rule]).into(),
        None if wanted.firewall => Reading::Unknown,
        None => Reading::Absent,
    };
    let enabled = |policies: &BTreeSet<firewall::Policy>| !policies.is_empty();
    let policy = |policies: Option<&BTreeSet<firewall::Policy>>| policies.map_or(Reading::Unknown, |entries| enabled(entries).then(|| json!(entries)).into());
    let applied = managed.applied.filter(|policies| !recorded_firewall || enabled(policies));
    let firewalls = firewalls.transpose();
    let active = firewalls.as_ref().ok().and_then(Option::as_ref).map(Option::as_ref);
    let withdrawn = BTreeSet::new();
    let observed = active.map(|seen| seen.map_or(&withdrawn, |seen| &seen.policies));
    let active = active.flatten();
    let was_enabled = applied.as_ref().map(enabled);
    let expected = wanted.firewall.then_some(true);
    let kept = was_enabled.filter(|&present| present);
    let configuration = |field, present| Field::compared(field, [known(expected), known(kept), known(present)]);
    let firewall_fields = [
        Field::compared("upkeep.firewall.enabled", [Value::Bool(wanted.firewall).into(), known(was_enabled), known(observed.map(enabled))]),
        Field::compared("upkeep.firewall.policy", [declared, policy(applied.as_ref()), policy(observed)]),
        configuration("upkeep.firewall.persistentRules", active.map(|seen| seen.boot_rules)),
        configuration("upkeep.firewall.bootUnit", active.map(|seen| seen.boot_unit)),
        configuration("upkeep.firewall.liveTable", active.map(|seen| seen.table != firewall::Table::Missing)),
        configuration("upkeep.firewall.liveRules", active.filter(|seen| seen.table != firewall::Table::Missing).map(|seen| seen.table == firewall::Table::Current)),
    ];
    let fields = packages.chain(fingerprints).chain(kernel).chain(profile).chain(firewall_fields.into_iter().flatten()).collect();
    let missing_policy = (recorded_firewall && applied.is_none()).then(|| machine.malformed("recorded host firewall policy", None));
    let unread = [installed.err(), files.err(), sysctls.err(), missing_policy, firewalls.err()].into_iter().flatten().collect();
    (fields, unread)
}

// --- [FIREWALL]

pub(crate) fn policy(
    named: &Environment,
    host: &Machine,
    routes: &[Addressed],
    granted: impl IntoIterator<Item = firewall::Opening>,
    (port, observed, inventory): (NonZero<u16>, Option<&ssh::Observation>, &Inventory),
) -> Option<firewall::Policy> {
    let observed = observed?;
    let ssh = observed.login.and_then(|(_, address)| NonZero::new(address.port())).unwrap_or(port);
    let interfaces = named
        .machines
        .iter()
        .filter(|machine| machine.id != host.id)
        .filter_map(|machine| {
            let name = machine.id.name();
            Some((name.clone(), inventory.machines.get(name)?.host.as_ref()?.addresses()?))
        })
        .chain(iter::once((host.id.name().clone(), observed.addresses()?)))
        .collect::<BTreeMap<_, _>>();
    let addresses = interfaces.get(host.id.name())?;
    let overlays = demand::overlay_addresses(&interfaces, &inventory.peers).into_values().flatten().map(IpNet::from);
    let here = |ingress: &Ingress| ingress.machine == host.id;
    let public = named.public_ingress(routes).filter(|ingress| here(ingress)).into_iter().flat_map(Ingress::ports).collect();
    let private_port = (named.ingress.as_ref().is_some_and(here) && routes.iter().any(|held| held.route.visibility == Visibility::Private)).then(|| ingress::Entry::Private.port());
    let networks = named.subnets_for(&host.id).map(|(network, _)| network).collect::<Vec<_>>();
    let private_from = named.networks.iter().filter(|network| networks.iter().any(|attached| attached.id == network.id || attached.is_peered_with(network)));
    let private = private_from.flat_map(|network| network.blocks.iter().copied()).chain(overlays).collect::<BTreeSet<_>>();
    let operators = networks.iter().copied().map(Some).chain(networks.is_empty().then_some(None));
    let operators = operators.flat_map(|network| named.operator_ranges(network).iter().map(IpNet::trunc));
    let is_private = host.server().is_some_and(|login| login.private == Some(true));
    let operators = operators.chain(private.iter().copied().filter(|_| is_private)).collect();
    let private_addresses = addresses.iter().copied().filter(|ip| private.iter().any(|source| source.contains(ip))).collect();
    let private = firewall::Opening::between(&private, &private_addresses).chain(granted).collect();
    Some(firewall::Policy { ssh, operators, public, private, private_port })
}
