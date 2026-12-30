use core::num::NonZero;
use core::time::Duration;
use core::{iter, slice};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use nonempty_collections::NEVec;
use serde::Deserialize;
use strum::VariantArray;
use tokio::time::{Instant, sleep};
use zirbana_firewall::Manager;
use zirbana_machine::commands::shell;
use zirbana_machine::facts::{Distribution, Platform, network::Interface};
use zirbana_machine::files::{Content, Node};
use zirbana_machine::packages::PackageManager;
use zirbana_machine::{Machine, MachineError};
use zirbana_service_manager::supervision::{Restart, Scope};
use zirbana_service_manager::units::{EnvironmentFile, Exec, KillMode, Limit, ServiceType, ServiceUnit, Unit, UnitName, UnitOptions, UnitType, Units};

use crate::configuration::{Configuration, ENTRY, FOLDER, Join, NodeName, OPTIONS, Phase, REVISION, Role, Token, TokenHash, Traffic, with_token};
use crate::convergence::PAUSE;
use crate::errors::{K3sError, Unsuitable};
use crate::release::{InvalidVersion, Release, Version};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const BINARY: &str = "/usr/local/bin/k3s";
pub(crate) const KUBECONFIG: &str = "/etc/rancher/k3s/k3s.yaml";
pub(crate) const SNAPSHOTS: &str = "/var/lib/rancher/k3s/server/db/snapshots";

pub(crate) const DATA: &str = "/var/lib/rancher/k3s";
const STARTED: &str = "/var/lib/rancher/k3s/started";
const DATABASE: &str = "/var/lib/rancher/k3s/server/db/etcd";
const LOG: &str = "/var/lib/rancher/k3s/server/db/etcd/member/wal";
const CONTENTS: &str = "/var/lib/rancher/k3s/server/db/etcd/member/snap/db";
const RESET: &str = "/var/lib/rancher/k3s/server/db/reset-flag";

pub(crate) const RECORDS: &str = r#"records() { grep -zaoE -e '/bootstrap/[0-9a-f]{12}.{1,24}' -e '[{]"id":[0-9]+,"peerURLs":[[][^]]*[]][^}]*[}]' -e '[0-9a-f]{1,16}removed' "$@"; }"#;

const UNITS: &str = "/etc/systemd/system";
const DESCRIPTION: &str = concat!("Lightweight Kubernetes, installed by ", env!("CARGO_PKG_NAME"));

const POLICY: &str = "k3s-selinux";
const REPOSITORY: &str = "/etc/yum.repos.d/rancher-k3s-common.repo";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [OBSERVATION]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Activity {
    Stopped,
    Starting,
    Running,
    Stopping,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Database {
    None,
    Initialized(Store),
    Tombstone,
    Reset(Store),
}

impl Database {
    #[must_use]
    pub const fn store(&self) -> Option<&Store> {
        match self {
            Self::Initialized(store) | Self::Reset(store) => Some(store),
            Self::None | Self::Tombstone => None,
        }
    }

    #[must_use]
    pub fn holds(&self, name: &str) -> bool { self.store().is_some_and(|store| store.member.as_deref() == Some(name)) }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Store {
    pub member: Option<String>,
    pub key: Option<BootstrapKey>,
    pub members: BTreeSet<NodeName>,
}

impl Store {
    pub(crate) async fn read(machine: &Machine, member: Option<String>) -> Result<Self, MachineError> {
        #[derive(Deserialize)]
        struct Member {
            id: u64,
            name: String,
        }
        const READ: &str = r#"
            test -f "$1" || exit 0
            records "$1"
            test $? -le 1"#;
        let records = machine.exec(shell(&format!("{RECORDS}\n{READ}")).args([CONTENTS])).await?;
        let records_of = || records.split(|byte| *byte == 0);
        let removed = records_of().filter_map(|record| u64::from_str_radix(str::from_utf8(record.strip_suffix(b"removed")?).ok()?, 16).ok()).collect::<BTreeSet<_>>();
        let members = records_of().filter_map(|record| machine.decode::<Member>("member of etcd", record).ok()).filter(|member| !removed.contains(&member.id));
        let members = members.filter_map(|member| NodeName::of_member(&member.name)).collect();
        Ok(Self { member, key: BootstrapKey::newest(&records), members })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct BootstrapKey {
    pub revision: u64,
    pub token: TokenHash,
}

impl BootstrapKey {
    pub(crate) fn newest(records: &[u8]) -> Option<Self> { records.split(|byte| *byte == 0).filter_map(Self::read).max() }

    fn read(record: &[u8]) -> Option<Self> {
        const CREATE_REVISION: u8 = 0x10;
        const MOD_REVISION: u8 = 0x18;
        let (token, fields) = record.strip_prefix(b"/bootstrap/")?.split_first_chunk::<12>()?;
        let (_, fields) = varint(fields.strip_prefix(&[CREATE_REVISION])?)?;
        let (revision, _) = varint(fields.strip_prefix(&[MOD_REVISION])?)?;
        Some(Self { revision, token: str::from_utf8(token).ok()?.to_owned().into() })
    }
}

fn varint(bytes: &[u8]) -> Option<(u64, &[u8])> {
    let (digits, rest) = bytes.split_at(bytes.iter().position(|byte| byte & 0x80 == 0)? + 1);
    let value = digits.iter().rev().try_fold(0_u64, |value, digit| value.checked_mul(0x80)?.checked_add((digit & 0x7F).into()))?;
    Some((value, rest))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Started {
    pub release: Result<Version, InvalidVersion>,
    pub revision: String,
    pub token: Token,
    pub at: Timestamp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
pub enum Expiration {
    #[display("its certificates ended at {_0}")]
    Passed(Timestamp),
    #[display("its certificates end at {_0}")]
    Near(Timestamp),
}

impl Expiration {
    async fn read(machine: &Machine, started: Timestamp) -> Result<Option<Self>, MachineError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct Listing {
            certificates: Option<Vec<Certificate>>,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct Certificate {
            usages: Vec<String>,
            expiry_time: Timestamp,
            residual_time: i64,
            status: Status,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "UPPERCASE")]
        enum Status {
            Ok,
            Warning,
            Expired,
            #[serde(rename = "NOT YET VALID")]
            NotYetValid,
        }
        let printed = machine.exec([BINARY, "certificate", "check", "--output", "json"]).await?;
        let Listing { certificates } = machine.decode("list of its certificates", &printed)?;
        let renewable = certificates.into_iter().flatten().filter(|certificate| !certificate.usages.iter().any(|usage| usage == "CertSign"));
        let expirations = renewable.filter_map(|Certificate { expiry_time: end, residual_time, status, .. }| {
            let (left, lifetime) = (SignedDuration::from_nanos(residual_time), end.duration_since(started));
            let is_renewable = lifetime.is_positive() && left.saturating_mul(2) < lifetime;
            match status {
                Status::Warning if is_renewable => Some(Self::Near(end)),
                Status::Expired if is_renewable => Some(Self::Passed(end)),
                Status::Ok | Status::Warning | Status::Expired | Status::NotYetValid => None,
            }
        });
        Ok(expirations.min())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Host {
    pub role: Role,
    pub activity: Activity,
    pub phase: Phase,
    pub configured: Option<Token>,
    pub started: Option<Started>,
    pub expiration: Option<Expiration>,
    pub token: Option<Token>,
    pub database: Database,
    pub failure: Option<String>,
}

impl Host {
    pub async fn observe(machine: &Machine) -> Result<Option<Self>, K3sError> {
        const TOKEN: &str = "/var/lib/rancher/k3s/server/token";
        const MEMBER: &str = "/var/lib/rancher/k3s/server/db/etcd/name";
        const TOMBSTONE: &str = "/var/lib/rancher/k3s/server/db/etcd/tombstone";
        let machine = machine.root();
        let Some(role) = installed(&machine).await? else { return Ok(None) };
        let paths = [ENTRY, REVISION, STARTED, TOKEN, MEMBER, TOMBSTONE, LOG, RESET].map(Path::new);
        let (nodes, state) = tokio::join!(machine.observe::<Vec<u8>>(paths), State::read(&machine, role));
        let (nodes, state) = (nodes?, state?);
        let exists = |path: &str| nodes.contains_key(Path::new(path));
        let text = |path: &str| match nodes.get(Path::new(path)) {
            Some(Node::File(file)) => Some(String::from_utf8_lossy(file.content.trim_ascii())),
            Some(Node::Folder | Node::Link { .. } | Node::Other) | None => None,
        };
        let store = async || Store::read(&machine, text(MEMBER).map(Cow::into_owned)).await;
        let database = match (exists(TOMBSTONE), exists(LOG), exists(RESET)) {
            (true, ..) => Database::Tombstone,
            (false, false, _) => Database::None,
            (false, true, false) => Database::Initialized(store().await?),
            (false, true, true) => Database::Reset(store().await?),
        };
        let configured = text(REVISION).and_then(|record| Token::from_record(record.split_ascii_whitespace().nth(1)?));
        let started = text(STARTED).and_then(|started| {
            let [revision, token, at, _, _, release] = started.split_ascii_whitespace().next_array()?;
            Some(Started { release: release.parse(), revision: revision.to_owned(), token: Token::from_record(token)?, at: Timestamp::from_second(at.parse().ok()?).ok()? })
        });
        let expiration = match (state.activity, &started) {
            (Activity::Running, Some(started)) => Expiration::read(&machine, started.at).await?,
            (Activity::Running | Activity::Stopped | Activity::Starting | Activity::Stopping, _) => None,
        };
        let phase = text(ENTRY).map_or(Ok(Phase::Voting), |entry| Phase::read(&machine, &entry))?;
        Ok(Some(Self {
            role,
            activity: state.activity,
            phase,
            configured,
            started,
            expiration,
            token: text(TOKEN).map(|token| token.parse()).transpose()?,
            database,
            failure: state.fatal.filter(|_| state.activity != Activity::Running),
        }))
    }

    pub(crate) fn is_current<const ROLE: Role>(&self, Member { configuration: Configuration { revision, token, .. }, release }: &Member<ROLE>) -> bool {
        let is_declared = |other: &Token| other.hash() == token.hash();
        let is_started = self.started.as_ref().is_some_and(|started| started.release == Ok(release.version) && started.revision == *revision && is_declared(&started.token));
        is_started && self.configured.as_ref().is_some_and(is_declared) && (self.activity != Activity::Running || self.token.as_ref().is_none_or(is_declared))
    }

    pub(crate) fn may_join_again(&self) -> bool { self.role == Role::Server && self.phase != Phase::Voting }

    pub(crate) const fn has_expired(&self) -> bool { matches!(self.expiration, Some(Expiration::Passed(_))) }

    pub(crate) fn tokens(&self) -> impl Iterator<Item = &Token> { self.configured.iter().chain(self.started.as_ref().map(|started| &started.token)).chain(&self.token) }

    pub(crate) fn accepts(&self, token: &Token) -> bool { self.started.as_ref().is_some_and(|started| started.token.hash() == token.hash()) }

    pub(crate) fn sealed(&self) -> Option<&TokenHash> {
        let BootstrapKey { token: key, .. } = self.database.store()?.key.as_ref()?;
        let opens = |token: &Token| token.hash() == *key;
        let is_opening = self.configured.as_ref().is_some_and(opens) && (self.activity == Activity::Stopped || self.started.as_ref().is_some_and(|started| opens(&started.token)));
        let is_open = self.activity == Activity::Running && !self.has_expired();
        (!is_open && !is_opening).then_some(key)
    }
}

struct State {
    activity: Activity,
    invocation: Option<String>,
    process: Option<String>,
    fatal: Option<String>,
    last: Option<String>,
}

impl State {
    async fn read(machine: &Machine, role: Role) -> Result<Self, MachineError> {
        const READ: &str = r#"
            state=$(systemctl show --property ActiveState,Job,InvocationID,ExecMainStartTimestampMonotonic -- "$1") || exit
            printf '%s\n' "$state"
            invocation=$(printf '%s\n' "$state" | sed -n 's/^InvocationID=//p')
            test -n "$invocation" || exit 0
            log=$(journalctl --quiet --boot --output cat --lines 2000 "_SYSTEMD_INVOCATION_ID=$invocation" | grep -E 'level=(fatal|error)|not ready: ')
            printf 'Fatal=%s\n' "$(printf '%s\n' "$log" | grep level=fatal | tail -n 1)"
            printf 'Last=%s\n' "$(printf '%s\n' "$log" | tail -n 1)""#;
        let printed = String::from_utf8_lossy_owned(machine.exec(shell(READ).args([role.unit().to_string()])).await?);
        let fields = printed.lines().filter_map(|line| line.split_once('=')).filter(|(_, value)| !matches!(*value, "" | "0")).collect::<BTreeMap<_, _>>();
        let activity = match (fields.get("ActiveState").copied(), fields.contains_key("Job")) {
            (Some("active"), false) => Activity::Running,
            (Some("deactivating"), _) => Activity::Stopping,
            (Some("inactive" | "failed") | None, false) => Activity::Stopped,
            (Some(_), _) | (None, true) => Activity::Starting,
        };
        let logged = |field: &str| fields.get(field).map(|line| message(line));
        let [invocation, process] = ["InvocationID", "ExecMainStartTimestampMonotonic"].map(|field| fields.get(field).map(|&value| value.to_owned()));
        Ok(Self { activity, invocation, process, fatal: logged("Fatal"), last: logged("Last") })
    }
}

// --- [INSTALLATION]

#[derive(Debug, Clone)]
pub(crate) struct Member<const ROLE: Role> {
    pub(crate) configuration: Configuration<ROLE>,
    pub(crate) release: Release,
}

impl<const ROLE: Role> Member<ROLE> {
    pub(crate) async fn install(&self, machine: &Machine, phase: &Phase, within: Duration) -> Result<(), K3sError> {
        let machine = &machine.root();
        match installed(machine).await? {
            Some(role) if role != ROLE => return Err(K3sError::OtherRole { host: machine.host().into_owned(), role }),
            Some(_) => (),
            None => Manager::active(machine).await?.map_or(Ok(()), |manager| Err(unsuitable(machine, Unsuitable::Firewall(manager))))?,
        }
        let (platform, distribution, interfaces) = tokio::join!(Platform::observe(machine), Distribution::observe(machine), Interface::observe(machine));
        let (platform, distribution, address) = (platform?, distribution?, self.configuration.address);
        let interface = interfaces?.into_iter().find(|interface| interface.addresses.iter().any(|assigned| assigned.network.addr() == address));
        let interface = interface.ok_or_else(|| unsuitable(machine, Unsuitable::Address(address)))?;
        load_modules(machine, self.configuration.traffic, &platform, &distribution, within).await?;
        let is_enforcing = install_policy(machine, &distribution, within).await?;
        Units::connect(machine, Scope::System).await?.install(slice::from_ref(&Self::unit(&interface.name, is_enforcing))).await?;
        self.release.install(machine, &platform, Path::new(BINARY), within).await?;
        if is_enforcing {
            machine.exec(["restorecon", BINARY]).await?;
        }
        let known = match ROLE {
            Role::Server => None,
            Role::Agent => Some(agent_options(machine).await?),
        };
        let files = self.configuration.files(|option| known.as_ref().is_none_or(|known| known.contains(option)));
        Ok(machine.place(files.into_iter().chain([self.configuration.entry(phase)])).await.map(drop)?)
    }

    pub(crate) async fn redirect(&self, machine: &Machine, join: Join) -> Result<(), K3sError> { Ok(machine.root().place([self.configuration.entry(&Phase::Joining(join))]).await.map(drop)?) }

    fn unit(interface: &str, is_enforcing: bool) -> Unit {
        const HAS_CLUSTER: &str = r#"test -e "$0" || test -d "$1" || { echo 'level=error msg="this host has neither a cluster to join nor a database"'; exit 1; }"#;
        const RECORD: &str = r#"mkdir -p "${0%/*}" && umask 077 && { cat "$1" && echo && date +%s && "$2" --version; } >"$0""#;
        const OPEN_FILES: u64 = 1_048_576;
        let script = |script: &str, arguments: &[&str]| Exec::from(NEVec::from(("/bin/sh".to_owned(), iter::chain(["-c", script], arguments.iter().copied()).map(str::to_owned).collect::<Vec<_>>())));
        let options = [ROLE.to_string(), format!("--flannel-iface={interface}")].into_iter().chain(is_enforcing.then(|| "--selinux".to_owned()));
        let UnitName { prefix: name, .. } = ROLE.unit();
        let environment_files = ["/etc/default", "/etc/sysconfig"].map(|folder| EnvironmentFile { path: Path::new(folder).join(&name), is_optional: true });
        let service = ServiceUnit {
            name,
            r#type: ServiceType::Notify,
            exec_condition: vec![script(HAS_CLUSTER, &[ENTRY, LOG])],
            exec_start_pre: vec![script(RECORD, &[STARTED, REVISION, BINARY])],
            exec_start: vec![Exec::from(NEVec::from((BINARY.to_owned(), options.collect::<Vec<_>>())))],
            restart: Some(Restart::Always),
            restart_delay: Some(Duration::from_secs(5)),
            timeout_start: Some(Limit::Infinity),
            kill_mode: Some(KillMode::Process),
            environment_files: environment_files.into(),
            delegate: Some(true),
            tasks_max: Some(Limit::Infinity),
            limit_core: Some(Limit::Infinity),
            limit_nofile: NonZero::new(OPEN_FILES).map(Limit::At),
            limit_nproc: Some(Limit::Infinity),
            ..
        };
        let network = BTreeSet::from([UnitName::new("network-online", UnitType::Target)]);
        let options = UnitOptions { description: Some(DESCRIPTION.to_owned()), wants: network.clone(), after: network, start_limit_interval: Some(Limit::At(Duration::ZERO)), .. };
        Unit { definition: service.into(), options, wanted_by: [UnitName::new("multi-user", UnitType::Target)].into() }
    }
}

// --- [START]

#[derive(Debug)]
pub(crate) struct Launch {
    role: Role,
    former: Option<String>,
    process: Option<String>,
}

impl Launch {
    pub(crate) async fn begun(&self, machine: &Machine, within: Duration) -> Result<(), K3sError> {
        let (machine, deadline) = (machine.root(), Instant::now() + within);
        loop {
            match State::read(&machine, self.role).await? {
                State { process, .. } if process.is_some() && process != self.process => break Ok(()),
                State { activity: Activity::Stopped, .. } => break Ok(()),
                State { last, .. } if Instant::now() >= deadline => break Err(K3sError::NotReady { host: machine.host().into_owned(), role: self.role, reason: last }),
                State { .. } => sleep(PAUSE).await,
            }
        }
    }

    pub(crate) async fn ready(&self, machine: &Machine, within: Duration) -> Result<(), K3sError> {
        let (machine, role, deadline) = (machine.root(), self.role, Instant::now() + within);
        let host = || machine.host().into_owned();
        loop {
            let State { activity, invocation, fatal, last, .. } = State::read(&machine, role).await?;
            match (activity, fatal.filter(|_| invocation != self.former)) {
                (Activity::Running, _) => break Ok(()),
                (_, Some(reason)) => break Err(K3sError::Failed { host: host(), role, reason: Some(reason) }),
                (Activity::Stopped, None) => break Err(K3sError::Failed { host: host(), role, reason: last }),
                (Activity::Starting | Activity::Stopping, None) if Instant::now() < deadline => sleep(PAUSE).await,
                (Activity::Starting | Activity::Stopping, None) => break Err(K3sError::NotReady { host: host(), role, reason: last }),
            }
        }
    }
}

// --- [END]

#[must_use]
#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
#[display("K3s and all of its containers on `{host}` have ended, and nothing starts them again")]
pub struct Halted {
    host: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Data {
    Snapshots,
    Volumes,
}

impl Data {
    const fn path(self) -> &'static str {
        match self {
            Self::Snapshots => SNAPSHOTS,
            Self::Volumes => "/var/lib/rancher/k3s/storage",
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PREPARATION]

async fn installed(machine: &Machine) -> Result<Option<Role>, K3sError> {
    const TRACES: [&str; 2] = ["/var/lib/rancher/k3s/server/tls", "/var/lib/rancher/k3s/agent/containerd"];
    let units = Role::VARIANTS.iter().map(|&role| (role, Path::new(UNITS).join(role.unit().to_string()))).collect::<Vec<_>>();
    let nodes = machine.observe::<Vec<u8>>(units.iter().map(|(_, path)| path.as_path()).chain(TRACES.iter().map(Path::new))).await?;
    let is_ours = |path: &Path| matches!(nodes.get(path), Some(Node::File(file)) if String::from_utf8_lossy(&file.content).contains(DESCRIPTION));
    let role = units.iter().find(|(_, path)| is_ours(path)).map(|(role, _)| *role);
    let foreign = nodes.keys().find(|path| !is_ours(path) && (role.is_none() || units.iter().any(|(_, unit)| unit == *path)));
    foreign.map_or(Ok(role), |path| Err(K3sError::Foreign { host: machine.host().into_owned(), path: path.clone() }))
}

fn unsuitable(machine: &Machine, reason: Unsuitable) -> K3sError { K3sError::Unsuitable { host: machine.host().into_owned(), reason } }

async fn load_modules(machine: &Machine, traffic: Traffic, platform: &Platform, distribution: &Distribution, within: Duration) -> Result<(), K3sError> {
    const LOAD: &str = r#"for module do test -d "/sys/module/$module" || modprobe -- "$module" 2>/dev/null || printf '%s\n' "$module"; done"#;
    let load = async || Ok::<_, MachineError>(String::from_utf8_lossy_owned(machine.exec(shell(LOAD).args(["br_netfilter", traffic.module()])).await?));
    let missing = match (load().await?, distribution.package_manager()) {
        (missing, Some(PackageManager::Dnf)) if !missing.is_empty() => {
            machine.ensure_packages(&[&format!("kernel-modules-extra-{}", platform.kernel)], within).await?;
            load().await?
        }
        (missing, _) => missing,
    };
    missing.is_empty().ok_or_else(|| unsuitable(machine, Unsuitable::Modules(missing.lines().map(str::to_owned).collect())))
}

async fn install_policy(machine: &Machine, distribution: &Distribution, within: Duration) -> Result<bool, K3sError> {
    let enforcing = machine.read(Path::new("/sys/fs/selinux/enforce")).await?;
    if enforcing.is_none_or(|enforcing| enforcing.trim_ascii() != b"1") {
        return Ok(false);
    }
    let major = distribution.version.as_deref().and_then(|version| version.split('.').next()?.parse::<u16>().ok());
    let policy = match (distribution.package_manager(), major) {
        (Some(PackageManager::Dnf), Some(9..=36)) => "centos/9",
        (Some(PackageManager::Dnf), Some(37..)) => "centos/8",
        _ => return Err(unsuitable(machine, Unsuitable::Policy(distribution.name.clone()))),
    };
    let base = format!("baseurl=https://rpm.rancher.io/k3s/stable/common/{policy}/noarch");
    let settings = ["[rancher-k3s-common-stable]", "name=Rancher K3s Common (stable)", &base, "enabled=1", "gpgcheck=1", "repo_gpgcheck=0", "gpgkey=https://rpm.rancher.io/public.key"];
    machine.place([(REPOSITORY, Content::file(format!("{}\n", settings.iter().format("\n")), 0o644))]).await?;
    machine.ensure_packages(&[POLICY], within).await?;
    Ok(true)
}

async fn agent_options(machine: &Machine) -> Result<BTreeSet<String>, MachineError> {
    let help = String::from_utf8_lossy_owned(machine.exec([BINARY, "agent", "--help"]).await?);
    Ok(help.lines().filter_map(|line| line.trim_start().strip_prefix("--")?.split([' ', ',']).next()).map(str::to_owned).collect())
}

// --- [ACTIVATION]

pub(crate) async fn start(machine: &Machine, role: Role) -> Result<Launch, K3sError> {
    let (machine, unit) = (machine.root(), role.unit());
    let State { invocation: former, process, .. } = State::read(&machine, role).await?;
    let units = Units::connect(&machine, Scope::System).await?;
    units.enable([unit.clone()]).await?;
    units.begin_restart(&unit).await?;
    Ok(Launch { role, former, process })
}

pub(crate) async fn resume(machine: &Machine, Host { role, activity, .. }: &Host, within: Duration) -> Result<(), K3sError> {
    match activity {
        Activity::Stopped | Activity::Stopping => start(machine, *role).await?.begun(machine, within).await,
        Activity::Starting | Activity::Running => Ok(Units::connect(&machine.root(), Scope::System).await?.enable([role.unit()]).await?),
    }
}

// --- [MEMBERSHIP]

pub(crate) async fn confirm(machine: &Machine) -> Result<(), K3sError> { Ok(machine.root().place([(ENTRY, Content::Absent)]).await.map(drop)?) }

pub(crate) async fn configure(machine: &Machine, token: &Token) -> Result<(), K3sError> {
    let machine = machine.root();
    let files = machine.contents::<Vec<u8>>([OPTIONS, REVISION].map(Path::new)).await?;
    let [options, record] = [OPTIONS, REVISION].map(|path| files.get(Path::new(path)).map_or_default(Vec::as_slice));
    let record = String::from_utf8_lossy(record);
    let revision = record.split_ascii_whitespace().next().ok_or_else(|| machine.malformed(REVISION, None))?;
    let files = with_token(machine.decode(OPTIONS, options)?, revision, token);
    Ok(machine.place(files).await.map(drop)?)
}

// --- [END]

pub async fn halt(machine: &Machine, grace: Duration) -> Result<Halted, K3sError> {
    const END: &str = r#"
        test "$(cat /proc/1/cgroup)" = 0::/init.scope || { echo 'the control groups of this host do not say which processes belong to K3s' >&2; exit 1; }
        cd /sys/fs/cgroup || exit
        processes() { find kubepods.slice system.slice/k3s.service system.slice/k3s-agent.service -name cgroup.procs -exec cat {} + 2>/dev/null; }
        mounts() {
            while read -r _ path _; do
                case $path in /run/k3s/*|/run/netns/cni-*|/var/lib/kubelet/*) printf '%s\n' "$path";; esac
            done </proc/self/mounts | sort -r
        }
        timeout "$1" systemctl stop kubepods.slice 2>/dev/null
        for attempt in 1 2 3 4 5 6 7 8 9 10; do
            running=$(processes)
            test -n "$running" || break
            kill -KILL $running 2>/dev/null
            sleep 0.5
        done
        mounts | while read -r path; do
            path=$(printf '%b' "$path")
            timeout "$1" umount -- "$path" 2>/dev/null || timeout "$1" umount -f -- "$path" 2>/dev/null
        done
        for process in $(processes); do printf 'process %s (%s)\n' "$process" "$(cat "/proc/$process/comm" 2>/dev/null)"; done
        mounts | sed 's/^/mount /'"#;
    let machine = machine.root();
    if let Some(role) = installed(&machine).await? {
        let units = Units::connect(&machine, Scope::System).await?;
        units.disable([role.unit()]).await?;
        units.stop([role.unit()]).await?;
    }
    let printed = String::from_utf8_lossy_owned(machine.exec(shell(END).args([grace.as_secs().max(1).to_string()])).await?);
    let host = machine.host().into_owned();
    match NEVec::try_from_vec(printed.lines().map(str::to_owned).collect()) {
        Some(left) => Err(K3sError::StillRunning { host, left }),
        None => Ok(Halted { host }),
    }
}

// --- [REMOVAL]

pub(crate) async fn clear(machine: &Machine) -> Result<(), K3sError> {
    let machine = machine.root();
    Units::connect(&machine, Scope::System).await?.stop([Role::Server.unit()]).await?;
    Ok(machine.place([DATABASE, RESET].map(|path| (path, Content::Absent))).await.map(drop)?)
}

pub(crate) async fn remove(machine: &Machine, retained: &BTreeSet<Data>, grace: Duration, within: Duration) -> Result<(), K3sError> {
    const DISCONNECT: &str = r#"
        PATH=$PATH:$1/data/current/bin:$1/data/current/bin/aux
        for link in cni0 flannel.1 flannel-v6.1 flannel-wg flannel-wg-v6 kube-ipvs0; do ip link delete "$link" 2>/dev/null; done
        for tables in iptables ip6tables; do
            command -v "$tables-restore" >/dev/null || continue
            "$tables-save" 2>/dev/null | awk '
                /^\*/ { ends = ""; print }
                /^:(KUBE|CNI|FLANNEL)-/ { chain = substr($1, 2); ends = ends "-X " chain "\n"; print ":" chain " - [0:0]" }
                /^-A / && $2 !~ /^(KUBE|CNI|FLANNEL)-/ && /[ "](KUBE|CNI|FLANNEL)-/ { sub(/^-A/, "-D"); print }
                /^COMMIT/ { printf "%s", ends; print }' | "$tables-restore" --noflush || exit
        done
        ipset list -name 2>/dev/null | grep '^KUBE-' | while read -r set; do ipset destroy "$set"; done
        rm -f /run/netns/cni-*
        while read -r _ _ _ root path _; do
            test "$path" = "$2" && test "$root" != / || continue
            case $path in *"$root") umount -- "$path" || exit;; *) case $root in *"$path") umount -- "$path" || exit;; esac;; esac
        done </proc/self/mountinfo"#;
    const DELETE: &str = r#"
        path=$1
        shift
        test -e "$path" || exit 0
        find "$path" ! -type d "$@" -exec rm -f -- {} + || exit
        test -d "$path" || exit 0
        refused=$(find "$path" -depth -type d "$@" -exec rmdir -- {} + 2>&1 | grep -v -e ': Directory not empty$' -e ': Device or resource busy$')
        test -z "$refused" || { printf '%s\n' "$refused" >&2; exit 1; }"#;
    const PARENTS: &str = r#"rmdir -- "$@" 2>/dev/null || :"#;
    const KUBELET: &str = "/var/lib/kubelet";
    const PATHS: [&str; 10] = [DATA, FOLDER, "/etc/rancher/node", "/run/k3s", "/run/flannel", KUBELET, "/var/lib/cni", "/var/log/pods", "/var/log/containers", BINARY];
    let machine = machine.root();
    let Some(role) = installed(&machine).await? else { return Ok(()) };
    halt(&machine, grace).await.map(drop)?;
    machine.exec(shell(DISCONNECT).args([DATA, KUBELET])).await?;
    let retained = retained.iter().flat_map(|data| [data.path().to_owned(), format!("{}/*", data.path())]).flat_map(|path| ["!".to_owned(), "-path".to_owned(), path]).collect::<Vec<_>>();
    for path in PATHS {
        machine.exec(shell(DELETE).args([path]).args(&retained)).await?;
    }
    machine.exec(shell(PARENTS).args(["/var/lib/rancher", "/etc/rancher"])).await?;
    if machine.read(Path::new(REPOSITORY)).await?.is_some() {
        machine.remove_packages(&[POLICY], within).await?;
        machine.place([(REPOSITORY, Content::Absent)]).await?;
    }
    Ok(Units::connect(&machine, Scope::System).await?.remove([role.unit()]).await?)
}

// --- [REPLIES]

fn message(line: &str) -> String {
    let text = line.split_once("msg=").map_or(line, |(_, text)| text);
    String::deserialize(&mut serde_json::Deserializer::from_str(text)).unwrap_or_else(|_| text.to_owned())
}
