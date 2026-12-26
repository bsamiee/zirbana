use core::{num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use futures::future::OptionFuture;
use ipnet::IpNet;
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::machine::{
    Machine,
    upkeep::{FilePath, KernelSetting, KernelValue, Maintenance, Package, Upkeep},
};
use zirbana::route::{Addressed, Ingress, Visibility};
use zirbana_docker::Project;
use zirbana_machine::commands::Privilege;
use zirbana_machine::{MachineError, firewall, sysctl};
use zirbana_ssh::Client;

use crate::DeploymentError;
use crate::drift::{Field, Reading};
use crate::inventory::{Inventory, ssh};
use crate::{ingress, ownership};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const FIREWALL: &str = "firewall";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
pub(crate) struct Recorded {
    packages: BTreeSet<Package>,
    files: BTreeMap<FilePath, Fingerprint>,
    sysctls: BTreeMap<KernelSetting, KernelValue>,
    firewall: bool,
    maintenance: Option<Maintenance>,
}

#[derive(Serialize, Deserialize)]
struct Fingerprint {
    mode: u32,
    sha256: String,
}

impl Recorded {
    pub(crate) fn new(upkeep: &Upkeep, maintenance: Option<Maintenance>) -> Self {
        let files = upkeep.files.iter().map(|(path, file)| (path.clone(), Fingerprint { mode: u32::from(file.mode), sha256: hex::encode(Sha256::digest(file.content.as_bytes())) })).collect();
        Self { packages: upkeep.packages.clone(), files, sysctls: upkeep.sysctls.clone(), firewall: upkeep.firewall, maintenance }
    }

    const fn owns_profile(&self) -> bool { !self.sysctls.is_empty() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn settings(values: &BTreeMap<KernelSetting, KernelValue>) -> BTreeMap<&str, String> { values.iter().map(|(key, value)| (key.as_ref(), value.to_string())).collect() }

pub(crate) async fn place(connection: &Client, wanted: &Upkeep, prior: Option<&Upkeep>, project: &Project, within: Duration) -> Result<(), DeploymentError> {
    let machine = zirbana_machine::Machine::from(connection.clone());
    let packages = wanted.packages.iter().map(AsRef::as_ref).collect::<Vec<_>>();
    machine.ensure_packages(&packages, within).await?;
    if !wanted.files.is_empty() {
        let files = wanted.files.iter().map(|(path, file)| (Path::new(path.as_ref()), file.content.as_bytes(), u32::from(file.mode))).collect::<Vec<_>>();
        machine.reconcile_files(&files, Privilege::Root).await?;
    }
    let settings = settings(&wanted.sysctls);
    let owner = ownership::owner(project).simple().to_string();
    OptionFuture::from((!wanted.sysctls.is_empty() || prior.is_some_and(|prior| !prior.sysctls.is_empty())).then(|| sysctl::reconcile(&machine, &owner, &settings))).await.transpose()?;
    Ok(())
}

pub(crate) async fn observe(
    machine: &zirbana_machine::Machine,
    owner: Uuid,
    wanted: &Recorded,
    recorded: Option<&Recorded>,
    previous: Option<&Upkeep>,
    policies: [Option<firewall::Firewall>; 2],
) -> (Vec<Field>, Vec<MachineError>) {
    let packages = wanted.packages.iter().map(AsRef::as_ref).collect::<Vec<_>>();
    let files = OptionFuture::from((!wanted.files.is_empty()).then(|| machine.file_fingerprints(wanted.files.keys().map(|path| Path::new(path.as_ref())), Privilege::Root)));
    let owner_name = owner.simple().to_string();
    let manages_profile = wanted.owns_profile() || recorded.is_some_and(Recorded::owns_profile) || previous.is_some_and(|prior| !prior.sysctls.is_empty());
    let sysctls = OptionFuture::from(manages_profile.then(|| sysctl::observe(machine, &owner_name, wanted.sysctls.keys().map(AsRef::as_ref))));
    let manages_firewall = wanted.firewall || recorded.is_some_and(|held| held.firewall) || previous.is_some_and(|held| held.firewall);
    let firewalls = OptionFuture::from(manages_firewall.then(|| firewall::observe(machine, owner)));
    let (packages, files, sysctls, firewalls) = tokio::join!(machine.installed_packages(&packages), files, sysctls, firewalls);
    let value = |present| Reading::from(json!(present));
    let known = |present: Option<bool>| present.map_or(Reading::Unknown, value);
    let packages = packages.map(|actual| {
        wanted
            .packages
            .iter()
            .filter_map(|package| {
                let recorded = recorded.and_then(|prior| prior.packages.contains(package).then_some(true));
                Field::compared(format!("upkeep.packages.{package}"), [value(true), known(recorded), value(actual.contains::<str>(package.as_ref()))])
            })
            .collect::<Vec<_>>()
    });
    let files = files.transpose().map(|actual| {
        actual
            .into_iter()
            .flat_map(|actual| {
                wanted.files.iter().flat_map(move |(path, wanted)| {
                    let held = recorded.and_then(|prior| prior.files.get(path));
                    let now = actual.get(Path::new(path.as_ref()));
                    let modes = [json!(wanted.mode).into(), held.map_or(Reading::Unknown, |held| json!(held.mode).into()), now.map(|state| json!(state.0)).into()];
                    let fingerprint = now.map(|state| hex::encode(state.1));
                    [
                        Field::compared(format!("upkeep.files.{path}.mode"), modes),
                        Field::compared(format!("upkeep.files.{path}.content"), private_readings(Some(&wanted.sha256), held.map(|held| &held.sha256), Reading::Unknown, fingerprint.as_ref())),
                    ]
                    .into_iter()
                    .flatten()
                })
            })
            .collect::<Vec<_>>()
    });
    let sysctls = sysctls.transpose().map(|actual| {
        actual
            .into_iter()
            .flat_map(|actual| {
                let text = |setting: &KernelValue| json!(setting.as_ref().split_ascii_whitespace().join(" ")).into();
                let live = wanted.sysctls.iter().filter_map(|(key, wanted)| {
                    let before = recorded.and_then(|prior| prior.sysctls.get(key)).map_or(Reading::Unknown, text);
                    let now = actual.live.get::<str>(key.as_ref()).map(|setting| json!(setting)).into();
                    Field::compared(format!("upkeep.sysctls.{key}"), [text(wanted), before, now])
                });
                let desired = sysctl::profile(&settings(&wanted.sysctls));
                let before = recorded.and_then(|prior| sysctl::profile(&settings(&prior.sysctls)));
                let absent = recorded.map_or(Reading::Unknown, |_| Reading::Absent);
                let profile = Field::compared("upkeep.sysctlProfile", private_readings(desired.as_ref(), before.as_ref(), absent, actual.profile.as_ref()));
                live.chain(profile).collect::<Vec<_>>()
            })
            .collect::<Vec<_>>()
    });
    let [firewall, boot, live] = match firewalls {
        Some(Ok(actual)) => {
            let was_enabled = recorded.map(|held| held.firewall);
            let has_policy = !actual.policy.is_empty();
            let policy = Field::compared("upkeep.firewall.enabled", [value(wanted.firewall), known(was_enabled), value(has_policy)]);
            let expected = wanted.firewall.then_some(true);
            let kept = was_enabled.filter(|enabled| *enabled);
            let configuration = |field, observed| Field::compared(field, [known(expected), known(kept), known(observed)]);
            let persisted = configuration("upkeep.firewall.persistentRules", has_policy.then_some(actual.persistent_rules));
            let [desired, applied] = policies.map(|entry| entry.map_or(Reading::Unknown, |rule| json!([rule]).into()));
            let configured = Field::compared("upkeep.firewall.policy", [desired, applied, json!(actual.policy).into()]);
            let boot = actual.boot_unit.map(|enabled| configuration("upkeep.firewall.bootUnit", has_policy.then_some(enabled)).into_iter().collect());
            let live = actual.live.map(|live| {
                let present = has_policy.then_some(live.is_some());
                let matches = live.and_then(|live| live.matches).filter(|_| has_policy);
                configuration("upkeep.firewall.liveTable", present).into_iter().chain(configuration("upkeep.firewall.liveRules", matches)).collect()
            });
            [Ok(policy.into_iter().chain(configured).chain(persisted).collect()), boot, live]
        }
        Some(Err(error)) => [Err(error), Ok(Vec::new()), Ok(Vec::new())],
        None => [Ok(Vec::new()), Ok(Vec::new()), Ok(Vec::new())],
    };
    let (fields, unread): (Vec<_>, Vec<_>) = [packages, files, sysctls, firewall, boot, live].into_iter().partition_result();
    (fields.into_iter().flatten().collect(), unread)
}

fn private_readings<T: PartialEq>(declared: Option<&T>, recorded: Option<&T>, missing: Reading, observed: Option<&T>) -> [Reading; 3] {
    let current = || json!("declared");
    let prior = |value: &T| if Some(value) == declared { current() } else { json!("recorded") };
    let now = |value: &T| if Some(value) == declared || recorded == Some(value) { prior(value) } else { json!("changed") };
    [declared.map(|_| current()).into(), recorded.map_or(missing, |value| prior(value).into()), observed.map(now).into()]
}

pub(crate) fn policy(named: &Environment, host: &Machine, routes: &[Addressed], (port, observed, inventory): (NonZero<u16>, Option<&ssh::Observation>, &Inventory)) -> Option<firewall::Firewall> {
    let observed = observed?;
    let addresses = observed.addresses()?;
    let ssh = observed.login.and_then(|(_, address)| NonZero::new(address.port())).unwrap_or(port);
    let overlays = named
        .machines
        .iter()
        .filter_map(|machine| {
            let name = machine.id.name();
            let facts = if machine.id == host.id { observed } else { inventory.machines.get(name)?.host.as_ref()? };
            let interfaces = facts.addresses()?;
            let peers = inventory.peers.iter().filter(|peer| peer.ready && peer.name.as_deref() == Some(name.as_ref()));
            let peer = peers.filter(|peer| !peer.observed.addresses.is_disjoint(&interfaces)).exactly_one().ok()?;
            Some(&interfaces & &peer.observed.addresses)
        })
        .flatten()
        .map(IpNet::from);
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
    let private_addresses = addresses.into_iter().filter(|ip| private.iter().any(|source| source.contains(ip))).collect();
    Some(firewall::Firewall { ssh, operators, public, private, private_addresses, private_port })
}
