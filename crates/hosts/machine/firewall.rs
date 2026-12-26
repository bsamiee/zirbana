use core::fmt;
use core::net::{IpAddr, SocketAddr};
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use ipnet::IpNet;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;
use zirbana_filesystem::digest;
use zirbana_terminal::process::ExitStatus;

use crate::Machine;
use crate::commands::{Privilege, shell};
use crate::errors::MachineError;
use crate::files::{Content, Placement};

// --- [VALUES] --------------------------------------------------------------------------

const SESSION: &str = "applying SSH session";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Firewall {
    pub ssh: NonZero<u16>,
    pub operators: BTreeSet<IpNet>,
    pub public: BTreeSet<u16>,
    pub private: BTreeSet<IpNet>,
    pub private_addresses: BTreeSet<IpAddr>,
    pub private_port: Option<u16>,
}

impl Firewall {
    fn destinations(&self) -> impl Iterator<Item = (&IpNet, &IpAddr)> {
        self.private.iter().flat_map(|source| self.private_addresses.iter().filter(move |ip| source.addr().is_ipv4() == ip.is_ipv4()).map(move |ip| (source, ip)))
    }
}

#[derive(Debug, Clone, Copy)]
pub enum Change<'policy> {
    Open(&'policy Firewall),
    Set(&'policy Firewall),
    Remove,
}

#[derive(Default, Serialize, Deserialize)]
struct Policies {
    live: Option<[u8; 32]>,
    #[serde(flatten)]
    owners: BTreeMap<Uuid, BTreeSet<Firewall>>,
}

struct Configuration {
    name: String,
    owners: PathBuf,
    rules: PathBuf,
    unit: PathBuf,
}

impl Configuration {
    fn new() -> Self {
        let name = env!("CARGO_PKG_NAME").replace('-', "_");
        let rules = Path::new("/etc/nftables.d").join(format!("{name}.nft"));
        let unit = Path::new("/etc/systemd/system").join(format!("{name}.service"));
        Self { name, owners: rules.with_extension("json"), rules, unit }
    }

    async fn read(&self, machine: &Machine) -> Result<(BTreeMap<PathBuf, Vec<u8>>, Policies), MachineError> {
        let files = machine.read_all([self.owners.as_path(), self.rules.as_path(), self.unit.as_path()], Privilege::Root).await?;
        let policies = files.get(&self.owners).map(|bytes| machine.decode("host firewall policies", bytes)).transpose()?.unwrap_or_default();
        Ok((files, policies))
    }

    fn program(&self) -> String {
        format!(
            "[Unit]\nDefaultDependencies=no\nWants=network-pre.target\nBefore=network-pre.target\nAfter=local-fs.target nftables.service\
                \n\n[Service]\nType=oneshot\nRemainAfterExit=yes\nExecStart=nft --file {}\n\n[Install]\nWantedBy=multi-user.target\n",
            self.rules.display()
        )
    }

    async fn enabled(&self, machine: &Machine) -> Result<bool, MachineError> {
        let unit = format!("{}.service", self.name);
        let reply = machine.run(["systemctl", "is-enabled", &unit], &[], Privilege::Root).await?;
        match reply.stdout.trim_ascii() {
            b"enabled" => Ok(true),
            b"enabled-runtime" | b"linked" | b"linked-runtime" | b"alias" | b"masked" | b"masked-runtime" | b"static" | b"indirect" | b"disabled" | b"generated" | b"transient" | b"not-found" =>
                Ok(false),
            _ => machine.require_success(reply, || format!("read current enablement of `{unit}`")).and_then(|_| Err(machine.malformed("firewall unit enablement", None))),
        }
    }

    async fn live(&self, machine: &Machine) -> Result<Option<[u8; 32]>, MachineError> {
        const LIST: &str = r#"command -v nft >/dev/null || exit 66; exec nft --json --stateless --numeric list table inet "$1""#;
        let reply = machine.run(shell(LIST, [&self.name]), &[], Privilege::Root).await?;
        match reply.status {
            ExitStatus::Exited(66) => Ok(None),
            ExitStatus::Exited(1) if String::from_utf8_lossy(&reply.stderr).contains("No such file or directory") => Ok(None),
            _ => {
                #[derive(Deserialize)]
                struct Rules {
                    nftables: Vec<Value>,
                }
                let bytes = machine.require_success(reply, || format!("read nftables table `{}`", self.name))?;
                let Rules { mut nftables } = machine.decode("host firewall rules", &bytes)?;
                nftables.retain(|entry| entry.get("metainfo").is_none() && entry.pointer("/rule/comment").and_then(Value::as_str) != Some(SESSION));
                nftables.iter_mut().filter_map(Value::as_object_mut).flat_map(serde_json::Map::values_mut).filter_map(Value::as_object_mut).for_each(|item| drop(item.remove("handle")));
                let rules = serde_json::to_vec(&nftables).map_err(|source| machine.failed("encode live firewall rules", Some(source.into())))?;
                Ok(Some(digest(rules.as_slice())?))
            }
        }
    }
}

#[derive(Debug)]
pub struct Observation {
    pub policy: BTreeSet<Firewall>,
    pub persistent_rules: bool,
    pub boot_unit: Result<bool, MachineError>,
    pub live: Result<Option<Live>, MachineError>,
}

#[derive(Debug)]
pub struct Live {
    pub matches: Option<bool>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn observe(machine: &Machine, owner: Uuid) -> Result<Observation, MachineError> {
    let configuration = Configuration::new();
    let (files, live) = tokio::join!(configuration.read(machine), configuration.live(machine));
    let (files, mut policies) = files?;
    let persistent_rules = files.get(&configuration.rules).is_some_and(|actual| actual.as_slice() == render(&configuration.name, &policies.owners, None).to_string().as_bytes());
    let policy = policies.owners.remove(&owner).unwrap_or_default();
    let boot_unit = match files.get(&configuration.unit) {
        Some(actual) if !policy.is_empty() && actual.as_slice() == configuration.program().as_bytes() => configuration.enabled(machine).await,
        _ => Ok(false),
    };
    let live = live.map(|live| live.map(|observed| Live { matches: policies.live.map(|prior| prior == observed) }));
    Ok(Observation { policy, persistent_rules, boot_unit, live })
}

pub async fn reconcile(machine: &Machine, owner: Uuid, change: Change<'_>, within: Duration) -> Result<bool, MachineError> {
    let configuration = Configuration::new();
    let Configuration { name, owners, rules, unit } = &configuration;
    let lock = Path::new("/run/lock").join(format!("{name}.lock"));
    let unit_name = format!("{name}.service");
    let update = async {
        let (files, mut policies) = configuration.read(machine).await?;
        let pending = match change {
            Change::Open(request) | Change::Set(request) => {
                machine.ensure_program("nft", "nftables", within).await?;
                let entries = policies.owners.entry(owner).or_default();
                if matches!(change, Change::Set(_)) {
                    entries.clear();
                }
                entries.insert(request.clone());
                entries.len() > 1
            }
            Change::Remove if files.is_empty() => return Ok(false),
            Change::Remove => {
                policies.owners.remove(&owner);
                false
            }
        };
        let session = machine.ssh_connection().await?;
        let live = render(name, &policies.owners, session).to_string();
        machine.exec(["nft", "--file", "-"], live.as_bytes(), Privilege::Root).await?;
        match policies.owners.first_key_value() {
            None => {
                if files.contains_key(unit) {
                    machine.exec(["systemctl", "disable", "--now", &unit_name], &[], Privilege::Root).await?;
                }
                machine.place(files.into_keys().map(|path| Placement { path, content: Content::Absent }).collect(), Privilege::Root).await?;
                machine.exec(["systemctl", "daemon-reload"], &[], Privilege::Root).await.map(drop)
            }
            Some(_) => {
                policies.live = configuration.live(machine).await?;
                let program = configuration.program();
                let persistent = render(name, &policies.owners, None).to_string();
                let encoded = serde_json::to_vec(&policies).map_err(|source| machine.failed("encode host firewall policies", Some(source.into())))?;
                let reload = files.get(unit).is_none_or(|bytes| bytes != program.as_bytes());
                let desired = [(owners.clone(), encoded), (rules.clone(), persistent.into_bytes()), (unit.clone(), program.into_bytes())];
                let changed = desired.into_iter().filter(|(path, bytes)| files.get(path) != Some(bytes));
                machine.place(changed.map(|(path, bytes)| Placement { path, content: Content::File { bytes, mode: 0o644 } }).collect(), Privilege::Root).await?;
                let enable = r#"test "$2" = false && test "$(systemctl is-enabled "$1")" = enabled || exec systemctl enable "$1""#;
                machine.exec(shell(enable, [&unit_name, &reload.to_string()]), &[], Privilege::Root).await.map(drop)
            }
        }?;
        Ok(pending)
    };
    machine.while_locked(&lock, Privilege::Root, update, core::convert::identity).await
}

fn render(name: &str, policies: &BTreeMap<Uuid, BTreeSet<Firewall>>, session: Option<(SocketAddr, SocketAddr)>) -> impl fmt::Display {
    fmt::from_fn(move |rules| {
        let family = |ip| match ip {
            IpAddr::V4(_) => "ip",
            IpAddr::V6(_) => "ip6",
        };
        writeln!(rules, "add table inet {name}\ndelete table inet {name}")?;
        if policies.is_empty() {
            return Ok(());
        }
        writeln!(
            rules,
            "table inet {name} {{\nchain input {{\ntype filter hook input priority filter; policy drop;\nct state established,related accept\
                \niifname \"lo\" accept\nip protocol icmp accept\nmeta l4proto ipv6-icmp accept\nip protocol udp udp sport 67 udp dport 68 accept\nmeta nfproto ipv6 udp sport 547 udp dport 546 accept"
        )?;
        session.into_iter().try_for_each(|(source, target)| {
            writeln!(
                rules,
                "{} saddr {} {} daddr {} tcp sport {} tcp dport {} tcp flags & ack == ack accept comment \"{SESSION}\"",
                family(source.ip()),
                source.ip(),
                family(target.ip()),
                target.ip(),
                source.port(),
                target.port()
            )
        })?;
        let entries = policies.values().flatten();
        let public = entries.clone().flat_map(|policy| &policy.public).collect::<BTreeSet<_>>();
        for policy in entries.clone() {
            for source in &policy.operators {
                writeln!(rules, "{} saddr {source} tcp dport {} accept", family(source.addr()), policy.ssh)?;
            }
            for (source, ip, port) in policy.destinations().filter_map(|(source, ip)| Some((source, ip, policy.private_port?))) {
                let family = family(source.addr());
                writeln!(rules, "{family} saddr {source} {family} daddr {ip} tcp dport {port} accept")?;
            }
        }
        public.iter().try_for_each(|port| writeln!(rules, "tcp dport {port} accept"))?;
        rules.write_str("}\nchain forward {\ntype filter hook forward priority filter - 1; policy accept;\nct state established,related accept\n")?;
        public.iter().try_for_each(|port| writeln!(rules, "ct status dnat meta l4proto tcp ct original proto-dst {port} accept"))?;
        entries.flat_map(Firewall::destinations).try_for_each(|(source, ip)| {
            let family = family(source.addr());
            writeln!(rules, "ct status dnat {family} saddr {source} ct original {family} daddr {ip} accept")
        })?;
        rules.write_str("ct status dnat drop\n}\n}\n")
    })
}
