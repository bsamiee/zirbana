use core::fmt;
use core::net::{IpAddr, SocketAddr};
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use futures::future::OptionFuture;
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
    live: Option<Fingerprints>,
    owners: BTreeMap<Uuid, BTreeSet<Firewall>>,
}

impl Policies {
    fn changes(&self, machine: &Machine, path: &Path, prior: Option<&[u8]>) -> Result<Vec<Placement>, MachineError> {
        let bytes = serde_json::to_vec(self).map_err(|source| machine.failed("encode host firewall policies", Some(source.into())))?;
        let placement = (prior != Some(bytes.as_slice())).then(|| Placement { path: path.to_owned(), content: Content::File { bytes, mode: 0o644 } });
        Ok(placement.into_iter().collect())
    }
}

#[derive(Serialize, Deserialize)]
struct Fingerprints {
    installed: [u8; 32],
    boot: [u8; 32],
}

#[derive(Deserialize)]
struct Rules {
    nftables: Vec<Value>,
}

impl Rules {
    fn contains(&self, name: &str) -> bool {
        self.nftables.iter().filter_map(|entry| entry.get("table")).any(|table| {
            let field = |key: &str| table.get(key).and_then(Value::as_str);
            (field("family"), field("name")) == (Some("inet"), Some(name))
        })
    }

    fn fingerprint(&self, machine: &Machine) -> Result<[u8; 32], MachineError> {
        let rules = serde_json::to_vec(&self.nftables).map_err(|source| machine.failed("encode live firewall rules", Some(source.into())))?;
        Ok(digest(rules.as_slice())?)
    }

    fn fingerprints(mut self, machine: &Machine, session: bool) -> Result<Fingerprints, MachineError> {
        let installed = self.fingerprint(machine)?;
        let exceptions = self.nftables.extract_if(.., |item| item.pointer("/rule/comment").and_then(Value::as_str) == Some(SESSION)).count();
        let boot = match exceptions {
            0 if !session => installed,
            1 if session => self.fingerprint(machine)?,
            _ => return Err(machine.malformed("firewall rule for the applying SSH session", None)),
        };
        Ok(Fingerprints { installed, boot })
    }
}

struct Configuration {
    name: String,
    owners: PathBuf,
    rules: PathBuf,
    unit: PathBuf,
    link: PathBuf,
}

impl Configuration {
    const TARGET: &str = "multi-user.target";
    const LIST: &str = r#"exec nft --json --stateless --numeric list table inet "$1""#;

    fn new() -> Self {
        let name = env!("CARGO_PKG_NAME").replace('-', "_");
        let rules = Path::new("/etc/nftables.d").join(format!("{name}.nft"));
        let units = Path::new("/etc/systemd/system");
        let service = format!("{name}.service");
        let link = units.join(format!("{}.wants", Self::TARGET)).join(&service);
        Self { name, owners: rules.with_extension("json"), rules, unit: units.join(service), link }
    }

    async fn read(&self, machine: &Machine) -> Result<(BTreeMap<PathBuf, Vec<u8>>, Policies), MachineError> {
        let files = machine.read_all([self.owners.as_path(), self.rules.as_path(), self.unit.as_path()], Privilege::Root).await?;
        let policies = match files.get(&self.owners) {
            None if files.is_empty() => Policies::default(),
            None => return Err(machine.malformed("host firewall policies", None)),
            Some(bytes) => {
                let policies: Policies = machine.decode("host firewall policies", bytes)?;
                (!policies.owners.is_empty() && policies.owners.values().all(|entries| !entries.is_empty())).then_some(policies).ok_or_else(|| machine.malformed("host firewall policies", None))?
            }
        };
        Ok((files, policies))
    }

    fn program(&self) -> String {
        format!(
            "[Unit]\nDefaultDependencies=no\nWants=network-pre.target\nBefore=network-pre.target\nAfter=local-fs.target nftables.service\
                \n\n[Service]\nType=oneshot\nRemainAfterExit=yes\nExecStart=nft --file {}\n\n[Install]\nWantedBy={}\n",
            self.rules.display(),
            Self::TARGET
        )
    }

    async fn enabled(&self, machine: &Machine) -> Result<bool, MachineError> {
        const SHOW: &str = r#"
            test -L "$2" && test "$2" -ef "$1" || exit 66
            exec systemctl show --all --property=LoadState,UnitFileState,FragmentPath,DropInPaths,NeedDaemonReload "${1##*/}""#;
        let reply = machine.run(shell(SHOW, [&self.unit, &self.link]), &[], Privilege::Root).await?;
        let reply = match reply.status {
            ExitStatus::Exited(66) => return Ok(false),
            _ => machine.require_success(reply, || format!("read firewall boot unit `{}`", self.unit.display()))?,
        };
        let text = str::from_utf8(&reply).map_err(|source| machine.malformed("firewall boot unit", Some(source.into())))?;
        let property = |key: &str| text.lines().find_map(|line| line.strip_prefix(key)).ok_or_else(|| machine.malformed(format!("firewall boot unit {key}"), None));
        let global = |path: &str| Path::new(path).parent().and_then(Path::file_stem) == self.unit.extension();
        Ok(property("LoadState=")? == "loaded"
            && property("UnitFileState=")? == "enabled"
            && Path::new(property("FragmentPath=")?) == self.unit
            && property("NeedDaemonReload=")? == "no"
            && property("DropInPaths=")?.split_ascii_whitespace().all(global))
    }

    fn table(&self, machine: &Machine, bytes: &[u8]) -> Result<Rules, MachineError> {
        let mut rules: Rules = machine.decode("host firewall rules", bytes)?;
        rules.contains(&self.name).ok_or_else(|| machine.malformed("host firewall table", None))?;
        rules.nftables.retain(|entry| entry.get("metainfo").is_none());
        rules.nftables.iter_mut().filter_map(Value::as_object_mut).flat_map(serde_json::Map::values_mut).filter_map(Value::as_object_mut).for_each(|item| drop(item.remove("handle")));
        Ok(rules)
    }

    async fn expected(&self, machine: &Machine, rules: &[u8], session: bool) -> Result<Fingerprints, MachineError> {
        let install = format!("nft -f - && {}", Self::LIST);
        let private = ["unshare", "--net", "sh", "-c", &install, "sh", &self.name];
        let bytes = machine.exec(private, rules, Privilege::Root).await?;
        self.table(machine, &bytes)?.fingerprints(machine, session)
    }

    async fn live(&self, machine: &Machine, required: bool) -> Result<Option<Rules>, MachineError> {
        let list = format!("command -v nft >/dev/null || exit 66; {}", Self::LIST);
        let reply = machine.run(shell(&list, [&self.name]), &[], Privilege::Root).await?;
        match reply.status {
            ExitStatus::Exited(66) if !required => return Ok(None),
            ExitStatus::Exited(1) => {
                let tables = machine.exec(["nft", "--json", "list", "tables"], &[], Privilege::Root).await?;
                if !machine.decode::<Rules>("nftables tables", &tables)?.contains(&self.name) {
                    return Ok(None);
                }
            }
            _ => {}
        }
        let bytes = machine.require_success(reply, || format!("read nftables table `{}`", self.name))?;
        self.table(machine, &bytes).map(Some)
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
    let (files, mut policies) = configuration.read(machine).await?;
    let persistent_rules = files.get(&configuration.rules).is_some_and(|actual| actual.as_slice() == render(&configuration.name, &policies.owners, None).to_string().as_bytes());
    let policy = policies.owners.remove(&owner).unwrap_or_default();
    let boot = async {
        match files.get(&configuration.unit) {
            Some(actual) if actual.as_slice() == configuration.program().as_bytes() => configuration.enabled(machine).await,
            _ => Ok(false),
        }
    };
    let (boot_unit, live) = tokio::join!(boot, configuration.live(machine, !files.is_empty()));
    let live = match live {
        Ok(Some(_)) if files.is_empty() => return Err(machine.malformed("host firewall policies", None)),
        Err(error) if files.is_empty() => return Err(error),
        Ok(Some(table)) => table.fingerprint(machine).map(|observed| Some(Live { matches: policies.live.map(|prior| prior.installed == observed || prior.boot == observed) })),
        Ok(None) => Ok(None),
        Err(error) => Err(error),
    };
    Ok(Observation { policy, persistent_rules, boot_unit, live })
}

pub async fn reconcile(machine: &Machine, owner: Uuid, change: Change<'_>, within: Duration) -> Result<BTreeSet<Firewall>, MachineError> {
    let configuration = Configuration::new();
    let Configuration { name, owners, rules, unit, link } = &configuration;
    let lock = Path::new("/run/lock").join(format!("{name}.lock"));
    let update = async {
        let (files, mut policies) = configuration.read(machine).await?;
        let required = !matches!(change, Change::Remove);
        OptionFuture::from(required.then(|| machine.ensure_program("nft", "nftables", within))).await.transpose()?;
        if files.is_empty() && configuration.live(machine, required).await?.is_some() {
            return Err(machine.malformed("host firewall policies", None));
        }
        let opening = match change {
            Change::Open(request) | Change::Set(request) if policies.owners.get(&owner).is_some_and(|active| active.contains(request)) => Vec::new(),
            Change::Open(request) | Change::Set(request) => {
                policies.owners.entry(owner).or_default().insert(request.clone());
                policies.live = None;
                policies.changes(machine, owners, None)?
            }
            Change::Remove => {
                let Some(_) = policies.owners.remove(&owner) else { return Ok(BTreeSet::new()) };
                Vec::new()
            }
        };
        if let Change::Set(request) = change {
            policies.owners.entry(owner).or_default().retain(|policy| policy == request);
        }
        let session = machine.ssh_connection().await?;
        let live = render(name, &policies.owners, session).to_string();
        let expected = policies.owners.first_key_value().map(|_| configuration.expected(machine, live.as_bytes(), session.is_some()));
        let expected = OptionFuture::from(expected).await.transpose()?;
        machine.place(opening, Privilege::Root).await?;
        machine.exec(["nft", "--file", "-"], live.as_bytes(), Privilege::Root).await?;
        match expected {
            None => {
                const DISABLE: &str = r#"
                    test ! -f "$1" || exec systemctl disable --now "${1##*/}"
                    test -L "$2" || exit 0
                    target=$(readlink -- "$2") || exit
                    case $target in "$1"|"../${1##*/}") exec unlink -- "$2";; esac"#;
                machine.exec(shell(DISABLE, [unit, link]), &[], Privilege::Root).await?;
                let retired = [unit, rules].into_iter().filter(|path| files.contains_key(*path)).cloned();
                machine.place(retired.map(|path| Placement { path, content: Content::Absent }).collect(), Privilege::Root).await?;
                machine.exec(["systemctl", "daemon-reload"], &[], Privilege::Root).await?;
                machine.remove(owners, Privilege::Root).await?;
            }
            Some(expected) => {
                let observed = configuration.live(machine, true).await?.ok_or_else(|| machine.malformed("installed firewall table", None))?;
                (observed.fingerprint(machine)? == expected.installed).ok_or_else(|| machine.failed("keep the requested firewall rules installed", None))?;
                policies.live = Some(expected);
                let program = configuration.program();
                let persistent = render(name, &policies.owners, None).to_string();
                let reload = files.get(unit).is_none_or(|bytes| bytes != program.as_bytes());
                let desired = [(rules.clone(), persistent.into_bytes()), (unit.clone(), program.into_bytes())];
                let changed = desired.into_iter().filter(|(path, bytes)| files.get(path) != Some(bytes));
                machine.place(changed.map(|(path, bytes)| Placement { path, content: Content::File { bytes, mode: 0o644 } }).collect(), Privilege::Root).await?;
                if reload || !configuration.enabled(machine).await? {
                    machine.exec(["systemctl".as_ref(), "enable".as_ref(), unit.file_name().unwrap_or_default()], &[], Privilege::Root).await?;
                    configuration.enabled(machine).await?.ok_or_else(|| machine.failed(format!("enable the installed firewall unit `{}`", unit.display()), None))?;
                }
                machine.place(policies.changes(machine, owners, files.get(owners).map(Vec::as_slice))?, Privilege::Root).await?;
            }
        }
        Ok(policies.owners.remove(&owner).unwrap_or_default())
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
        entries.clone().try_for_each(|policy| {
            policy.operators.iter().try_for_each(|source| writeln!(rules, "{} saddr {source} tcp dport {} accept", family(source.addr()), policy.ssh))?;
            policy.destinations().filter_map(|(source, ip)| Some((source, ip, policy.private_port?))).try_for_each(|(source, ip, port)| {
                let family = family(source.addr());
                writeln!(rules, "{family} saddr {source} {family} daddr {ip} tcp dport {port} accept")
            })
        })?;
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
