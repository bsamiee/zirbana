use core::convert::identity;
use core::net::{IpAddr, SocketAddr};
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use ipnet::IpNet;
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_terminal::process::ExitStatus;

use crate::commands::{Privilege, shell};
use crate::files::Content;
use crate::units::{Unit, Units};
use crate::{Machine, MachineError};

// --- [VALUES] --------------------------------------------------------------------------

const NAME: &str = env!("CARGO_PKG_NAME");
const RECORD: &str = concat!("/etc/nftables.d/", env!("CARGO_PKG_NAME"), ".json");
const RULES: &str = concat!("/etc/nftables.d/", env!("CARGO_PKG_NAME"), ".nft");

const LOCK: &str = concat!("/run/lock/", env!("CARGO_PKG_NAME"), ".lock");

const LIST: &str = r#"
    tables=$(nft list tables inet) || exit
    case "
$tables
" in *"
table inet $1
"*) exec nft --stateless --numeric list table inet "$1";; esac"#;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [POLICIES]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Policy {
    pub ssh: NonZero<u16>,
    pub operators: BTreeSet<IpNet>,
    pub public: BTreeSet<u16>,
    pub private: BTreeSet<Opening>,
    pub private_port: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Opening {
    pub source: IpNet,
    pub address: IpAddr,
    pub port: Option<NonZero<u16>>,
}

impl Opening {
    pub fn between(sources: &BTreeSet<IpNet>, addresses: &BTreeSet<IpAddr>) -> impl Iterator<Item = Self> {
        let pairs = sources.iter().cartesian_product(addresses).filter(|(source, address)| source.addr().is_ipv4() == address.is_ipv4());
        pairs.map(|(&source, &address)| Self { source, address, port: None })
    }

    fn rule(&self) -> String {
        let (Self { source, address, port }, family) = (self, family(self.address));
        let port = port.iter().map(|port| format!("meta l4proto tcp ct original proto-dst {port} ")).format("");
        format!("ct status dnat {family} saddr {source} ct original {family} daddr {address} {port}accept")
    }
}

#[derive(Debug, Clone, Copy)]
pub enum Change<'policy> {
    Open(&'policy Policy),
    Set(&'policy Policy),
    Remove,
}

impl Change<'_> {
    fn apply(self, current: &BTreeSet<Policy>) -> BTreeSet<Policy> {
        match self {
            Self::Open(policy) => current.iter().chain([policy]).cloned().collect(),
            Self::Set(policy) => [policy.clone()].into(),
            Self::Remove => BTreeSet::new(),
        }
    }
}

// --- [OBSERVATION]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Table {
    Missing,
    Changed,
    Current,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observation {
    pub policies: BTreeSet<Policy>,
    pub boot_rules: bool,
    pub boot_unit: bool,
    pub table: Table,
}

impl Observation {
    #[must_use]
    pub const fn is_current(&self) -> bool { self.boot_rules && self.boot_unit && matches!(self.table, Table::Current) }
}

// --- [RECORD]

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Record {
    session: Option<(SocketAddr, SocketAddr)>,
    owners: BTreeMap<Uuid, BTreeSet<Policy>>,
}

impl Record {
    async fn read(machine: &Machine) -> Result<Option<Self>, MachineError> {
        let unit = boot_unit().path();
        let files = machine.read_all([Path::new(RECORD), Path::new(RULES), &unit], Privilege::Root).await?;
        let Some(record) = files.get(Path::new(RECORD)) else {
            let table = match table(machine).await {
                Err(MachineError::Command { source, .. }) if source.status == ExitStatus::Exited(127) => String::new(),
                table => table?,
            };
            return (files.is_empty() && table.is_empty()).then_some(None).ok_or_else(|| machine.malformed("host firewall policies", None));
        };
        machine.decode("host firewall policies", record).map(Some)
    }

    fn content(&self, machine: &Machine) -> Result<(&'static Path, Content), MachineError> {
        let record = serde_json::to_vec(self).map_err(|source| machine.failed("encode host firewall policies", Some(source.into())))?;
        Ok((Path::new(RECORD), Content::file(record, 0o644)))
    }

    fn with(&self, session: Option<(SocketAddr, SocketAddr)>, owner: Uuid, desired: BTreeSet<Policy>) -> Self {
        let others = self.owners.iter().filter(|(other, _)| **other != owner).map(|(other, policies)| (*other, policies.clone()));
        Self { session, owners: others.chain([(owner, desired)]).filter(|(_, policies)| !policies.is_empty()).collect() }
    }

    fn rules(&self, session: Option<(SocketAddr, SocketAddr)>) -> String {
        let clear = format!("add table inet {NAME}\ndelete table inet {NAME}\n");
        let Some(_) = self.owners.first_key_value() else { return clear };
        let policies = || self.owners.values().flatten();
        let ports = policies().flat_map(|policy| &policy.public).collect::<BTreeSet<_>>();
        let session = session.map(|(source, target)| {
            let (family, port) = (family(source.ip()), target.port());
            format!("{family} saddr {} {family} daddr {} tcp sport {} tcp dport {port} tcp flags & ack == ack accept comment \"applying SSH session\"", source.ip(), target.ip(), source.port())
        });
        let operators = policies().flat_map(|policy| policy.operators.iter().map(move |source| format!("{} saddr {source} tcp dport {} accept", family(source.addr()), policy.ssh)));
        let private = policies().flat_map(|policy| {
            let whole = policy.private.iter().filter(|opening| opening.port.is_none());
            policy.private_port.into_iter().cartesian_product(whole).map(|(port, Opening { source, address, .. })| {
                let family = family(*address);
                format!("{family} saddr {source} {family} daddr {address} tcp dport {port} accept")
            })
        });
        let input = session.into_iter().chain(operators).chain(private).chain(ports.iter().map(|port| format!("tcp dport {port} accept")));
        let private = policies().flat_map(|policy| &policy.private).map(Opening::rule);
        let forward = ports.iter().map(|port| format!("ct status dnat meta l4proto tcp ct original proto-dst {port} accept")).chain(private);
        format!(
            r#"{clear}table inet {NAME} {{
    chain input {{
        type filter hook input priority filter; policy drop;
        ct state established,related accept
        iifname "lo" accept
        ip protocol icmp accept
        meta l4proto ipv6-icmp accept
        ip protocol udp udp sport 67 udp dport 68 accept
        meta nfproto ipv6 udp sport 547 udp dport 546 accept
        {}
    }}
    chain forward {{
        type filter hook forward priority filter - 1; policy accept;
        ct state established,related accept
        {}
        ct status dnat drop
    }}
}}
"#,
            input.format("\n        "),
            forward.format("\n        ")
        )
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn observe(machine: &Machine, owner: Uuid) -> Result<Option<Observation>, MachineError> {
    let observing = async {
        let Some(mut record) = Record::read(machine).await? else { return Ok(None) };
        let (boot, applied) = (record.rules(None), record.rules(record.session));
        let Some(policies) = record.owners.remove(&owner) else { return Ok(None) };
        let units = Units(vec![boot_unit()]);
        let (rules, boot_unit, table, boot_table, applied_table) =
            tokio::join!(machine.read(Path::new(RULES), Privilege::Root), units.are_installed(machine), table(machine), expected_table(machine, &boot), expected_table(machine, &applied));
        let (table, expected) = (table?, [boot_table?, applied_table?]);
        let table = match table.as_str() {
            "" => Table::Missing,
            _ if expected.contains(&table) => Table::Current,
            _ => Table::Changed,
        };
        Ok(Some(Observation { policies, boot_rules: rules?.is_some_and(|rules| rules == boot.as_bytes()), boot_unit: boot_unit?, table }))
    };
    machine.while_locked(Path::new(LOCK), Privilege::Root, observing, identity).await
}

pub async fn reconcile(machine: &Machine, owner: Uuid, change: Change<'_>, within: Duration) -> Result<BTreeSet<Policy>, MachineError> {
    let update = async {
        let record = match (Record::read(machine).await?, change) {
            (None, Change::Remove) => return Ok(BTreeSet::new()),
            (Some(record), Change::Remove) if !record.owners.is_empty() && !record.owners.contains_key(&owner) => return Ok(BTreeSet::new()),
            (record, Change::Open(_) | Change::Set(_) | Change::Remove) => record.unwrap_or_default(),
        };
        let desired = change.apply(&record.owners.get(&owner).cloned().unwrap_or_default());
        machine.ensure_program("nft", "nftables", within).await?;
        let session = machine.ssh_connection().await?;
        let settled = record.with(session, owner, desired.clone());
        let rules = settled.rules(session);
        let expected = expected_table(machine, &rules).await?;
        machine.place([record.content(machine)?], Privilege::Root).await?;
        machine.exec(["nft", "--file", "-"], rules.as_bytes(), Privilege::Root).await?;
        (table(machine).await? == expected).ok_or_else(|| machine.failed("keep the requested firewall rules installed", None))?;
        let (units, boot) = (Units(vec![boot_unit()]), Path::new(RULES));
        let record = match settled.owners.first_key_value() {
            Some(_) => {
                machine.place([(boot, Content::file(settled.rules(None), 0o644))], Privilege::Root).await?;
                units.install(machine).await?;
                settled.content(machine)?
            }
            None => {
                units.remove(machine).await?;
                machine.place([(boot, Content::Absent)], Privilege::Root).await?;
                (Path::new(RECORD), Content::Absent)
            }
        };
        machine.place([record], Privilege::Root).await?;
        Ok(desired)
    };
    machine.while_locked(Path::new(LOCK), Privilege::Root, update, identity).await
}

fn boot_unit() -> Unit {
    Unit {
        name: format!("{NAME}.service"),
        settings: format!(
            "[Unit]\nDefaultDependencies=no\nWants=network-pre.target\nBefore=network-pre.target\nAfter=local-fs.target nftables.service\
                \n\n[Service]\nType=oneshot\nRemainAfterExit=yes\nExecStart=nft --file {RULES}\n"
        ),
        targets: &["multi-user.target"],
    }
}

async fn table(machine: &Machine) -> Result<String, MachineError> { listing(machine, machine.exec(shell(LIST, [NAME]), &[], Privilege::Root).await?) }

async fn expected_table(machine: &Machine, rules: &str) -> Result<String, MachineError> {
    let install = shell(&format!("nft --file - || exit\n{LIST}"), [NAME]);
    listing(machine, machine.exec(["unshare", "--net"].map(Into::into).into_iter().chain(install), rules.as_bytes(), Privilege::Root).await?)
}

fn listing(machine: &Machine, table: Vec<u8>) -> Result<String, MachineError> { String::from_utf8(table).map_err(|source| machine.malformed("host firewall table", Some(source.into()))) }

const fn family(address: IpAddr) -> &'static str {
    match address {
        IpAddr::V4(_) => "ip",
        IpAddr::V6(_) => "ip6",
    }
}
