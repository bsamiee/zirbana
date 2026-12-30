use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use core::time::Duration;
use core::{fmt, slice};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use futures::future::BoxFuture;
use ipnet::{IpNet, Ipv4Net};
use itertools::Itertools;
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_firewall::{Family, Table};
use zirbana_machine::commands::shell;
use zirbana_machine::files::Content;
use zirbana_machine::{Machine, MachineError};
use zirbana_service_manager::ServiceError;
use zirbana_service_manager::supervision::Scope;
use zirbana_service_manager::units::{Exec, ServiceType, ServiceUnit, Unit, UnitName, UnitOptions, UnitType, Units};

use super::{Contact, PublicKey};
use crate::mesh::MeshError;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CONFIGURATION]

#[derive(Debug)]
pub(super) struct InterfaceSection {
    pub(super) port: NonZero<u16>,
    pub(super) mtu: NonZero<u16>,
    pub(super) addresses: BTreeSet<Ipv4Net>,
}

#[derive(Debug)]
pub(super) struct PeerSection {
    pub(super) key: PublicKey,
    pub(super) endpoint: Option<SocketAddr>,
    pub(super) keeps_alive: bool,
    pub(super) addresses: BTreeSet<Ipv4Addr>,
}

impl fmt::Display for PeerSection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        const KEEPALIVE_SECONDS: u16 = 25;
        writeln!(formatter, "\n[Peer]\nPublicKey = {}", self.key)?;
        self.addresses.iter().try_for_each(|address| writeln!(formatter, "AllowedIPs = {address}/32"))?;
        self.endpoint.iter().try_for_each(|endpoint| writeln!(formatter, "Endpoint = {endpoint}"))?;
        self.keeps_alive.then_some(KEEPALIVE_SECONDS).iter().try_for_each(|interval| writeln!(formatter, "PersistentKeepalive = {interval}"))
    }
}

#[derive(Debug)]
pub(super) struct Connections {
    pub(super) peers: Vec<PeerSection>,
    pub(super) relayed: BTreeSet<Ipv4Addr>,
}

// --- [KEYS]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Keys {
    pub(super) current: PublicKey,
    pub(super) next: Option<PublicKey>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Registration {
    pub(super) name: String,
    pub(super) request: Uuid,
}

// --- [DEVICES]

#[derive(Debug)]
pub(super) struct Device<'network> {
    machine: Machine,
    interface: &'network str,
    folder: PathBuf,
}

impl<'network> Device<'network> {
    pub(super) fn new(machine: &Machine, interface: &'network str) -> Self { Self { machine: machine.root(), interface, folder: Path::new("/etc/wireguard").join(interface) } }

    // --- [KEYS]

    pub(super) async fn register(&self, registration: &Registration) -> Result<PublicKey, MachineError> {
        let key = match self.registered().await? {
            Some((held, keys)) if held.request == registration.request => keys.current,
            Some(_) | None => {
                self.prepare_key().await?;
                self.switch_key().await?
            }
        };
        let record = serde_json::to_vec(registration).map_err(|source| self.machine.failed("record its membership", Some(source.into())))?;
        self.machine.place([(self.folder.join("member"), Content::file(record, 0o600))]).await?;
        Ok(key)
    }

    pub(super) async fn registered(&self) -> Result<Option<(Registration, Keys)>, MachineError> {
        const SUBJECT: &str = "membership in WireGuard";
        const READ: &str = r#"
            test ! -e "$1/member" || {
                cat -- "$1/member" && printf '\0' && wg pubkey <"$1/key" && printf '\0' || exit
                test ! -e "$1/next" || wg pubkey <"$1/next" && printf '\0'
            }"#;
        let reply = self.machine.exec(shell(READ).args([&self.folder])).await?;
        let read = |&[registration, current, next]: &[&[u8]; 3]| {
            let next = match next {
                [] => None,
                next => Some(self.public_key(next)?),
            };
            Ok((self.machine.decode(SUBJECT, registration)?, Keys { current: self.public_key(current)?, next }))
        };
        self.machine.records::<3>(SUBJECT, &reply)?.first().map(read).transpose()
    }

    pub(super) async fn prepare_key(&self) -> Result<(), MachineError> {
        const GENERATE: &str = r#"
            umask 077
            mkdir -p -- "$1" && touch -- "$1/peers" || exit
            test -s "$1/next" || { wg genkey >"$1/.next" && sync -- "$1/.next" && mv -- "$1/.next" "$1/next" && sync -- "$1"; }"#;
        self.machine.exec(shell(GENERATE).args([&self.folder])).await.map(drop)
    }

    pub(super) async fn switch_key(&self) -> Result<PublicKey, MachineError> {
        const SWITCH: &str = r#"
            test ! -e "$1/next" || { mv -- "$1/next" "$1/key" && sync -- "$1"; } || exit
            exec wg pubkey <"$1/key""#;
        self.public_key(&self.machine.exec(shell(SWITCH).args([&self.folder])).await?)
    }

    fn public_key(&self, text: &[u8]) -> Result<PublicKey, MachineError> {
        str::from_utf8(text).ok().and_then(|text| text.trim_ascii().parse().ok()).ok_or_else(|| self.machine.malformed("public key of WireGuard", None))
    }

    // --- [INTERFACE]

    pub(super) async fn configure(&self, InterfaceSection { port, mtu, addresses }: &InterfaceSection, connections: Option<&Connections>) -> Result<(), MeshError> {
        let connected = connections.map(|Connections { peers, relayed }| [("peers", peers.iter().format("").to_string()), ("relay.nft", self.relay(relayed))]);
        let files = connected.into_iter().flatten().map(|(name, text)| (self.folder.join(name), Content::file(text, 0o600)));
        self.machine.place(files.chain([(self.script(), Content::file(include_bytes!("interface.sh"), 0o600))])).await?;
        let settings = [port.to_string(), mtu.to_string()].into_iter().chain(addresses.iter().map(Ipv4Net::to_string));
        let command = self.command("start", settings);
        self.machine.exec(&command).await?;
        let (units, unit) = (self.units().await?, self.unit(command));
        units.install(slice::from_ref(&unit)).await?;
        Ok(units.start([&unit]).await?)
    }

    pub(super) async fn remove(&self) -> Result<(), MeshError> {
        const FORGET: &str = r#"
            test ! -e "$2" || sh "$2" stop || exit
            test ! -e "$1" || find "$1" -mindepth 1 ! -name member -delete && rm -rf -- "$1""#;
        self.units().await?.remove([self.unit_name()]).await?;
        self.machine.exec(shell(FORGET).args([&self.folder, &self.script()])).await?;
        Ok(())
    }

    fn relay(&self, relayed: &BTreeSet<Ipv4Addr>) -> String {
        let (family, interface) = (Family::Netdev, self.interface);
        let table = relayed.first().map(|_| {
            let forward = format!(r#"ip daddr {{ {} }} fwd ip to ip daddr device "{interface}""#, relayed.iter().format(", "));
            Table { family, name: interface.to_owned(), body: format!("chain ingress {{\ntype filter hook ingress device \"{interface}\" priority filter;\n{forward}\n}}") }
        });
        format!("add table {family} {interface}\ndelete table {family} {interface}\n{}", table.iter().format(""))
    }

    fn script(&self) -> PathBuf { self.folder.join("interface.sh") }

    fn command(&self, action: &str, settings: impl IntoIterator<Item = String>) -> NEVec<String> {
        let words = [self.script().display().to_string(), action.to_owned()];
        NEVec::from(("sh".to_owned(), words.into_iter().chain(settings).collect()))
    }

    // --- [BOOT]

    fn units(&self) -> BoxFuture<'_, Result<Units<'_>, ServiceError>> { Box::pin(Units::connect(&self.machine, Scope::System)) }

    fn unit_name(&self) -> UnitName { UnitName::new(&format!("wireguard-{}", self.interface), UnitType::Service) }

    fn unit(&self, start: NEVec<String>) -> Unit {
        let target = |name: &str| UnitName::new(name, UnitType::Target);
        let service = ServiceUnit {
            name: self.unit_name().prefix,
            r#type: ServiceType::Oneshot,
            remain_after_exit: Some(true),
            exec_start: vec![Exec::from(start)],
            exec_stop: vec![Exec::from(self.command("stop", []))],
            ..
        };
        let options = UnitOptions {
            description: Some(format!("WireGuard interface {}", self.interface)),
            wants: [target("network")].into(),
            after: [target("network-pre")].into(),
            before: [target("network"), UnitName::new("docker", UnitType::Service)].into(),
            ..
        };
        Unit { definition: service.into(), options, wanted_by: [target("multi-user")].into() }
    }

    // --- [CONTACTS]

    pub(super) async fn contacts(&self) -> Result<BTreeMap<PublicKey, Contact>, MachineError> {
        const SUBJECT: &str = "peers of WireGuard";
        const READ: &str = r#"for table in allowed-ips endpoints latest-handshakes transfer; do wg show "$1" "$table" && printf '\0' || exit; done; date +%s && printf '\0'"#;
        let reply = self.machine.exec(shell(READ).args([self.interface])).await?;
        let records = self.machine.records::<5>(SUBJECT, &reply)?;
        let read = || {
            let [tables @ .., clock] = records.first()?;
            let [addresses, endpoints, handshakes, transfers] = tables.try_map(rows)?;
            let now = str::from_utf8(clock).ok()?.trim_ascii().parse::<u64>().ok()?;
            let contacts = addresses.into_iter().map(|(key, addresses)| {
                let (received, sent) = transfers.get(&key)?.split_once('\t')?;
                let contact = Contact {
                    addresses: addresses.split(' ').filter(|address| *address != NONE).map(|address| address.parse::<IpNet>().ok()).collect::<Option<_>>()?,
                    endpoint: Some(*endpoints.get(&key)?).filter(|endpoint| *endpoint != NONE).map(str::parse).transpose().ok()?,
                    last_handshake: Some(handshakes.get(&key)?.parse::<u64>().ok()?).filter(|second| *second > 0).map(|second| Duration::from_secs(now.saturating_sub(second))),
                    received: received.parse().ok()?,
                    sent: sent.parse().ok()?,
                };
                Some((key, contact))
            });
            contacts.collect::<Option<BTreeMap<_, _>>>()
        };
        read().ok_or_else(|| self.machine.malformed(SUBJECT, None))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const NONE: &str = "(none)";

fn rows(table: &[u8]) -> Option<BTreeMap<PublicKey, &str>> {
    let rows = str::from_utf8(table).ok()?.lines().map(|row| row.split_once('\t'));
    rows.map(|row| row.and_then(|(key, value)| Some((key.parse().ok()?, value)))).collect()
}
