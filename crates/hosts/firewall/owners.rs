use core::{net::IpAddr, time::Duration};
use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_machine::commands::shell;
use zirbana_machine::{Machine, MachineError};

use crate::errors::FirewallError;
use crate::listing::listed;
use crate::policy::{Policy, table};
use crate::ruleset::{self, Observation, Ruleset};

// --- [VALUES] --------------------------------------------------------------------------

const NAME: &str = "host-firewall";

const LOCK: &str = "/run/host-firewall.lock";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [OWNERS]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Open,
    Set,
}

impl Change {
    pub fn apply(self, current: &Policy, policy: &Policy) -> Policy {
        match self {
            Self::Open => current | policy,
            Self::Set => policy.clone(),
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
pub struct Owners(BTreeMap<Uuid, Policy>);

impl Owners {
    pub fn policy(&self, owner: Uuid) -> Option<&Policy> { self.0.get(&owner) }

    pub fn with(mut self, owner: Uuid, change: Change, policy: &Policy) -> Self {
        let next = change.apply(&self.0.remove(&owner).unwrap_or_default(), policy);
        self.0.extend(Some((owner, next)).filter(|(_, next)| *next != Policy::NONE));
        self
    }

    pub fn admits(&self, caller: IpAddr, port: u16) -> bool {
        let mut hosts = self.0.values().filter_map(|policy| policy.host.as_ref()).peekable();
        hosts.peek().is_none() || hosts.any(|host| host.admits(caller, port))
    }

    async fn read(machine: &Machine) -> Result<Option<Self>, FirewallError> {
        let (root, path) = (machine.root(), ruleset::path(NAME));
        match root.read(&path).await? {
            Some(saved) => Ok(Some(machine.decode("owners of the host firewall", ruleset::comment(&saved))?)),
            None => {
                let live = listed(&root, &[format!("inet {NAME}")].into(), None).await?;
                live.is_empty().then_some(None).ok_or_else(|| FirewallError::Unattributed { host: machine.host().into_owned(), path })
            }
        }
    }

    fn ruleset(&self, machine: &Machine) -> Result<Ruleset, FirewallError> {
        let comment = serde_json::to_string(self).map_err(|source| machine.failed("encode the owners of its firewall", Some(source.into())))?;
        let joint = self.0.values().fold(Policy::NONE, |joint, policy| &joint | policy);
        Ok(Ruleset { name: NAME.to_owned(), comment, tables: vec![table(NAME, &joint)] })
    }
}

// --- [HOSTS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display, derive_more::FromStr)]
#[display(rename_all = "lowercase")]
pub enum Manager {
    Firewalld,
    Ufw,
}

impl Manager {
    pub async fn active(machine: &Machine) -> Result<Option<Self>, MachineError> {
        const ACTIVE: &str = "
            ! systemctl is-active --quiet firewalld.service 2>/dev/null || { echo firewalld; exit; }
            test ! -x /usr/sbin/ufw || ! grep -qs '^ENABLED=yes' /etc/ufw/ufw.conf || echo ufw";
        let printed = machine.text(shell(ACTIVE)).await?;
        let active = Some(printed.trim()).filter(|name| !name.is_empty()).map(str::parse).transpose();
        active.map_err(|_| machine.malformed("active firewall manager", None))
    }

    pub const fn disabling(self) -> &'static str {
        match self {
            Self::Firewalld => "systemctl disable --now firewalld",
            Self::Ufw => "ufw disable",
        }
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

    pub async fn reconcile(self, change: Change, policy: &Policy, within: Duration) -> Result<Policy, FirewallError> {
        let Self { machine, owner } = self;
        let changing = async {
            let current = Owners::read(machine).await?.unwrap_or_default();
            let is_absent = current.policy(owner).is_none();
            let owners = current.with(owner, change, policy);
            let Some(next) = owners.policy(owner) else {
                match owners.0.first_key_value() {
                    _ if is_absent => (),
                    Some(_) => owners.ruleset(machine)?.install(machine, within).await?,
                    None => Ruleset::remove(machine, NAME).await?,
                }
                return Ok(Policy::NONE);
            };
            if policy.host.is_some()
                && let Some(manager) = Manager::active(machine).await?
            {
                return Err(FirewallError::Managed { host: machine.host().into_owned(), manager });
            }
            if let Some((caller, port)) = machine.ssh_connection().await?.map(|(caller, target)| (caller.ip(), target.port())) {
                owners.admits(caller, port).ok_or_else(|| FirewallError::Excluded { host: machine.host().into_owned(), caller, port })?;
            }
            owners.ruleset(machine)?.install(machine, within).await?;
            Ok(next.clone())
        };
        machine.root().while_locked(Path::new(LOCK), changing, FirewallError::from).await
    }
}
