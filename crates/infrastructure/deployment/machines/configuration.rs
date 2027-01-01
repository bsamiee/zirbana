use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::{error::Report, path::Path};

use futures::future::OptionFuture;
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
use zirbana::reference::Address;
use zirbana_docker::Project;
use zirbana_firewall::{Change, Firewall, FirewallError, Installed, Manager, Policy};
use zirbana_machine::files::{Content, Node};
use zirbana_machine::sysctl;
use zirbana_provisioning::desired::ObservedState;
use zirbana_provisioning::record::Record;
use zirbana_ssh::Client;

use crate::DeploymentError;
use crate::changes::observation::{Field, Reading, ResourceObservation, private_readings};
use crate::definition::disclosure::Printable;
use crate::errors::refused;
use crate::host::ownership;
use crate::machines::hosts::Facts;
use crate::operator::Operator;
use crate::state::Snapshot;
use crate::state::work::machines::Runtime;
use crate::state::work::steps::StepKind;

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
        let ruled = state.ruled(project, machine).into_iter();
        ruled.filter(|(_, (owner, policy))| self.held(*owner) != *policy || !is_intact && **policy != Policy::NONE).map(|(address, _)| address).collect()
    }

    pub(crate) fn observation(&self, operator: &Operator<'_>, state: &Snapshot, machine: &Machine, facts: &Facts, desired: Option<&Policy>) -> ResourceObservation {
        let (name, runtime) = (machine.id.name(), Address::from(StepKind::Runtime(machine.id.name())));
        let engine = state.outputs::<Runtime>(&runtime).and_then(Option::as_deref).or_else(|| state.work_of::<Runtime>(&runtime)?.engine.id());
        let identity = [
            Field::compared("hostKey", [Reading::Unknown, Reading::known(state.hosts.get(name)), Reading::known(Some(facts.connection.host_key().to_string()))]),
            Field::compared("engine", [Reading::Unknown, Reading::known(engine), Reading::known(facts.engine_id())]),
        ];

        let ruled = state.ruled(&operator.project, name);
        let is_installed = ruled.values().any(|(_, policy)| **policy != Policy::NONE);
        let is_expected = machine.upkeep.firewall || desired.is_some_and(|policy| *policy != Policy::NONE);
        let shown = |policy: &Policy| Reading::from((*policy != Policy::NONE).then(|| json!(policy)));
        let policies = ruled.iter().filter_map(|(address, &(owner, policy))| {
            let (field, declared) = if *address == runtime { ("policy".to_owned(), desired.map_or(Reading::Unknown, shown)) } else { (address.subject().to_string(), Reading::Unknown) };
            let observed = self.firewall.as_ref().map_or(Reading::Unknown, |_| shown(self.held(owner)));
            Field::compared(format!("upkeep.firewall.{field}"), [declared, shown(policy), observed])
        });
        let installed = self.firewall.as_ref().ok().and_then(Option::as_ref);
        let ruleset = installed.filter(|_| is_installed || ruled.values().any(|(owner, _)| *self.held(*owner) != Policy::NONE)).map(|installed| &installed.ruleset);
        let admitted = ruleset.filter(|_| !matches!(operator.mesh(), Some(Mesh::Netbird(_))));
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

        let unruled = self.firewall.as_ref().err().filter(|_| is_expected || is_installed).map(|error| Report::new(error).to_string());
        let is_unaddressed = machine.upkeep.firewall && desired.is_some() && facts.addresses().is_none();
        let unaddressed = is_unaddressed.then(|| "host addresses for the firewall policy could not be read".to_owned());
        let unread = self.unread.iter().cloned().chain(unruled).chain(unaddressed).join("; ");
        let fields = chain!(identity.into_iter().flatten(), self.fields.iter().cloned(), policies, intact);
        let state = if unread.is_empty() { ObservedState::Current } else { ObservedState::Unread(unread) };
        ResourceObservation::from(state).with_fields(fields)
    }

    pub(crate) fn refusals(&self, project: &Project, state: &Snapshot, Machine { id, .. }: &Machine, facts: &Facts, (change, policy): (Change, &Policy)) -> Vec<DeploymentError> {
        let (name, runtime) = (id.name(), Address::from(StepKind::Runtime(id.name())));
        if *policy == Policy::NONE || !self.changed_rules(state, project, name).contains(&runtime) && state.holds(&runtime, name, change, policy) {
            return Vec::new();
        }
        let managed = self.manager.map(|manager| {
            let disabling = manager.disabling();
            format!("{manager} manages the firewall of {id} and would keep closed what `upkeep.firewall` opens. Turn it off there with `{disabling}`, or leave out `upkeep.firewall`")
        });
        let excluded = || {
            let (caller, target) = facts.login?;
            let owners = self.firewall.as_ref().ok()?.as_ref().map_or_default(|installed| installed.owners.clone());
            let (owner, next) = (state.rules_owner(project, &runtime, name), change.apply(state.policy(&runtime, name), policy));
            let is_admitted = owners.with(owner, change, &next).admits(caller.ip(), target.port());
            (!is_admitted).then(|| format!("its firewall would shut out {}, from where this run logs in to {id}. Add it to `operators`, or run `apply` from an address in them", caller.ip()))
        };
        managed.into_iter().chain(excluded()).map(|reason| refused(&runtime, reason)).collect()
    }

    fn held(&self, owner: Uuid) -> &Policy { self.firewall.as_ref().ok().and_then(|installed| installed.as_ref()?.owners.policy(owner)).unwrap_or(const { &Policy::NONE }) }
}

impl Printable for HostSettings {}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Snapshot {
    pub(crate) fn has_profile(&self, name: &Name) -> bool {
        let mut requests = self.record(&StepKind::Runtime(name).into()).into_iter().flat_map(Record::requests);
        requests.any(|request| request.work_of::<Runtime>().is_some_and(|runtime| runtime.upkeep.is_some()))
    }
}

fn recorded<'state>(state: &'state Snapshot, name: &Name) -> Option<&'state Upkeep> { Some(&state.work_of::<Runtime>(&Address::from(StepKind::Runtime(name)))?.upkeep.as_ref()?.declared) }
fn settings(values: &BTreeMap<KernelSetting, KernelValue>) -> BTreeMap<&str, String> { values.iter().map(|(key, value)| (key.as_ref(), value.to_string())).collect() }

impl Operator<'_> {
    pub(crate) async fn place_upkeep(&self, machine: &zirbana_machine::Machine, wanted: &Upkeep, within: Duration) -> Result<(), DeploymentError> {
        let packages = wanted.packages.iter().map(AsRef::as_ref).collect_vec();
        machine.ensure_packages(&packages, within).await?;
        let files = wanted.files.iter().map(|(path, file)| (Path::new(path.as_ref()), Content::file(file.content.as_bytes(), file.mode.bits())));
        machine.root().place(files).await?;
        let owner = ownership::owner(&self.project).simple().to_string();
        Ok(sysctl::reconcile(machine, &owner, &settings(&wanted.sysctls)).await.map(drop)?)
    }
}
