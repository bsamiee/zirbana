use core::{net::IpAddr, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_machine::Machine;

use crate::errors::FirewallError;
use crate::listing::live_rules;
use crate::manager::Manager;
use crate::policy::{Policy, table};
use crate::ruleset::{self, Observation, Ruleset};

// --- [VALUES] --------------------------------------------------------------------------

const NAME: &str = "host-firewall";

const LOCK: &str = "/run/host-firewall.lock";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum Change<'policy> {
    Open(&'policy Policy),
    Set(&'policy Policy),
    Remove,
}

impl Change<'_> {
    fn apply(self, current: BTreeSet<Policy>) -> BTreeSet<Policy> {
        match self {
            Self::Open(policy) => current.into_iter().chain([policy.clone()]).collect(),
            Self::Set(policy) => [policy.clone()].into(),
            Self::Remove => BTreeSet::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    pub owners: Owners,
    pub ruleset: Observation,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Owners(BTreeMap<Uuid, BTreeSet<Policy>>);

impl Owners {
    #[must_use]
    pub fn policies(&self, owner: Uuid) -> Option<&BTreeSet<Policy>> { self.0.get(&owner) }

    #[must_use]
    pub fn with(mut self, owner: Uuid, change: Change<'_>) -> Self {
        let policies = change.apply(self.0.remove(&owner).unwrap_or_default());
        self.0.extend(Some((owner, policies)).filter(|(_, policies)| !policies.is_empty()));
        self
    }

    #[must_use]
    pub fn admits(&self, caller: IpAddr, port: u16) -> bool {
        let mut hosts = self.0.values().flatten().filter_map(|policy| policy.host.as_ref()).peekable();
        hosts.peek().is_none() || hosts.any(|host| host.admits(caller, port))
    }

    async fn read(machine: &Machine) -> Result<Option<Self>, FirewallError> {
        let (root, path) = (machine.root(), ruleset::path(NAME));
        match root.read(&path).await? {
            Some(saved) => Ok(Some(machine.decode("owners of the host firewall", ruleset::comment(&saved))?)),
            None => {
                let live = live_rules(&root, &[format!("inet {NAME}")].into()).await?;
                live.is_empty().then_some(None).ok_or_else(|| FirewallError::Unattributed { host: machine.host().into_owned(), path })
            }
        }
    }

    async fn require_login(&self, machine: &Machine) -> Result<(), FirewallError> {
        let Some((caller, target)) = machine.ssh_connection().await? else { return Ok(()) };
        self.admits(caller.ip(), target.port()).ok_or_else(|| FirewallError::Excluded { host: machine.host().into_owned(), caller: caller.ip(), port: target.port() })
    }

    fn ruleset(&self, machine: &Machine) -> Result<Ruleset, FirewallError> {
        let comment = serde_json::to_string(self).map_err(|source| machine.failed("encode the owners of its firewall", Some(source.into())))?;
        Ok(Ruleset { name: NAME.to_owned(), comment, tables: vec![table(NAME, self.0.values().flatten())] })
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Firewall<'machine> {
    pub machine: &'machine Machine,
    pub owner: Uuid,
}

impl Firewall<'_> {
    pub async fn observe(machine: &Machine) -> Result<Option<Installed>, FirewallError> {
        let observing = async {
            let Some(owners) = Owners::read(machine).await? else { return Ok(None) };
            let ruleset = owners.ruleset(machine)?.observe(machine).await?;
            Ok(Some(Installed { owners, ruleset }))
        };
        machine.root().while_locked(Path::new(LOCK), observing, FirewallError::from).await
    }

    pub async fn reconcile(self, change: Change<'_>, within: Duration) -> Result<BTreeSet<Policy>, FirewallError> {
        let Self { machine, owner } = self;
        let changing = async {
            let current = Owners::read(machine).await?.unwrap_or_default();
            let is_absent = current.policies(owner).is_none();
            let owners = current.with(owner, change);
            match change {
                Change::Remove if is_absent => return Ok(BTreeSet::new()),
                Change::Remove => (),
                Change::Open(policy) | Change::Set(policy) => {
                    if policy.host.is_some()
                        && let Some(manager) = Manager::active(machine).await?
                    {
                        return Err(FirewallError::Managed { host: machine.host().into_owned(), manager });
                    }
                    owners.require_login(machine).await?;
                }
            }
            match owners.0.first_key_value() {
                Some(_) => owners.ruleset(machine)?.install(machine, within).await?,
                None => Ruleset::remove(machine, NAME).await?,
            }
            Ok(owners.policies(owner).cloned().unwrap_or_default())
        };
        machine.root().while_locked(Path::new(LOCK), changing, FirewallError::from).await
    }
}
