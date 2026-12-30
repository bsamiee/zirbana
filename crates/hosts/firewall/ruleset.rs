use core::fmt::{self, Display};
use core::{slice, time::Duration};
use std::collections::BTreeSet;
use std::path::PathBuf;

use itertools::Itertools;
use nonempty_collections::nev;
use zirbana_machine::{Machine, files::Content};
use zirbana_service_manager::supervision::Scope;
use zirbana_service_manager::units::{DropIn, Exec, ServiceType, ServiceUnit, Unit, UnitName, UnitOptions, UnitType, Units};

use crate::errors::FirewallError;
use crate::listing::{Difference, compare, declared_rules, live_rules};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [TABLES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
#[display(rename_all = "lowercase")]
pub enum Family {
    Arp,
    Bridge,
    Inet,
    Ip,
    Ip6,
    Netdev,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Table {
    pub family: Family,
    pub name: String,
    pub body: String,
}

impl Table {
    fn id(&self) -> String { format!("{} {}", self.family, self.name) }
}

impl Display for Table {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { writeln!(out, "table {} {} {{\n{}\n}}", self.family, self.name, self.body) }
}

// --- [OBSERVATION]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observation {
    pub is_saved: bool,
    pub is_enabled: bool,
    pub difference: Difference,
    pub admitted: BTreeSet<String>,
}

impl Observation {
    #[must_use]
    pub const fn is_current(&self) -> bool { self.is_saved && self.is_enabled && self.difference.is_empty() }
}

// --- [RULESETS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ruleset {
    pub name: String,
    pub comment: String,
    pub tables: Vec<Table>,
}

impl Ruleset {
    pub async fn install(&self, machine: &Machine, within: Duration) -> Result<(), FirewallError> {
        let (root, path, text, unit, ids) = (machine.root(), path(&self.name), self.text(), self.unit(), self.ids());
        root.ensure_program("nft", "nftables", within).await?;
        let declared = declared_rules(&root, &text).await?;
        let former = saved_tables(&root.read(&path).await?.unwrap_or_default());
        let units = Units::connect(machine, Scope::System).await?;
        root.place([(path, Content::file(text, 0o644))]).await?;
        units.install(slice::from_ref(&unit)).await?;
        units.override_units(&self.name, &[self.reload()]).await?;
        units.restart([&unit]).await?;
        delete_tables(&root, &former - &ids).await?;
        let (difference, _) = compare(&declared, &live_rules(&root, &ids).await?);
        difference.is_empty().ok_or_else(|| FirewallError::Contested { host: machine.host().into_owned(), ruleset: self.name.clone(), difference })
    }

    pub async fn observe(&self, machine: &Machine) -> Result<Observation, FirewallError> {
        let (root, path, text, unit, reload, ids) = (machine.root(), path(&self.name), self.text(), self.unit(), self.reload(), self.ids());
        let units = Units::connect(machine, Scope::System).await?;
        let (is_installed, reloads) = (units.are_installed(slice::from_ref(&unit)), units.are_overridden(&self.name, slice::from_ref(&reload)));
        let (saved, is_installed, reloads, declared, live) = tokio::join!(root.read(&path), is_installed, reloads, declared_rules(&root, &text), live_rules(&root, &ids));
        let (difference, admitted) = compare(&declared?, &live?);
        Ok(Observation { is_saved: saved?.is_some_and(|saved| saved == text.as_bytes()), is_enabled: is_installed? && reloads?, difference, admitted })
    }

    pub async fn remove(machine: &Machine, name: &str) -> Result<(), FirewallError> {
        let (root, path) = (machine.root(), path(name));
        delete_tables(&root, saved_tables(&root.read(&path).await?.unwrap_or_default())).await?;
        let units = Units::connect(machine, Scope::System).await?;
        units.override_units(name, &[DropIn { unit: UnitName::new("nftables", UnitType::Service), .. }]).await?;
        units.remove([UnitName::new(name, UnitType::Service)]).await?;
        root.place([(path, Content::Absent)]).await?;
        Ok(())
    }

    fn ids(&self) -> BTreeSet<String> { self.tables.iter().map(Table::id).collect() }

    fn text(&self) -> String {
        let comment = self.comment.lines().format_with("", |line, write| write(&format_args!("# {line}\n")));
        format!("{comment}{}{}", deletion(&self.ids()), self.tables.iter().format(""))
    }

    fn load(&self) -> Exec { nev!["nft".to_owned(), "--file".to_owned(), path(&self.name).display().to_string()].into() }

    fn unit(&self) -> Unit {
        let network = BTreeSet::from([UnitName::new("network-pre", UnitType::Target)]);
        let service = ServiceUnit { name: self.name.clone(), r#type: ServiceType::Oneshot, exec_start: vec![self.load()], remain_after_exit: Some(true), .. };
        Unit {
            definition: service.into(),
            options: UnitOptions {
                default_dependencies: Some(false),
                wants: network.clone(),
                before: network,
                after: [UnitName::new("nftables", UnitType::Service), UnitName::new("local-fs", UnitType::Target)].into(),
                ..
            },
            wanted_by: [UnitName::new("multi-user", UnitType::Target)].into(),
        }
    }

    fn reload(&self) -> DropIn {
        let load = vec![Exec { ignores_failure: true, ..self.load() }];
        DropIn { unit: UnitName::new("nftables", UnitType::Service), exec_start_post: load.clone(), exec_reload: load.clone(), exec_stop_post: load, .. }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn path(name: &str) -> PathBuf { PathBuf::from(format!("/etc/nftables.d/{name}.nft")) }

pub(crate) fn comment(saved: &[u8]) -> &[u8] { saved.split(|&byte| byte == b'\n').next().and_then(|line| line.strip_prefix(b"# ")).unwrap_or_default() }

fn deletion(ids: &BTreeSet<String>) -> String { ids.iter().format_with("", |id, write| write(&format_args!("add table {id}\ndelete table {id}\n"))).to_string() }

fn saved_tables(saved: &[u8]) -> BTreeSet<String> { String::from_utf8_lossy(saved).lines().filter_map(|line| line.strip_prefix("delete table ")).map(str::to_owned).collect() }

async fn delete_tables(root: &Machine, ids: BTreeSet<String>) -> Result<(), FirewallError> {
    let Some(_) = ids.first() else { return Ok(()) };
    root.open(["nft", "--file", "-"]).await?.success(deletion(&ids).as_bytes()).await?;
    Ok(())
}
