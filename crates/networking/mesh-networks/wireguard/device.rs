use core::net::Ipv4Addr;
use core::slice;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use base64::{Engine, engine::general_purpose::STANDARD};
use futures::future::BoxFuture;
use itertools::Itertools;
use nonempty_collections::NEVec;
use uuid::Uuid;
use zirbana_accounts::Identity;
use zirbana_firewall::{Family, Table};
use zirbana_machine::commands::shell;
use zirbana_machine::files::Content;
use zirbana_machine::{Machine, MachineError};
use zirbana_service_manager::ServiceError;
use zirbana_service_manager::supervision::Scope;
use zirbana_service_manager::units::{Exec, ServiceType, ServiceUnit, Unit, UnitName, UnitOptions, UnitType, Units};

use super::Contact;
use crate::mesh::MeshError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(super) struct Registration {
    pub(super) name: String,
    pub(super) request: Uuid,
    pub(super) keys: NEVec<Identity>,
}

#[derive(Debug)]
pub(super) struct Device<'network> {
    machine: Machine,
    interface: &'network str,
    folder: PathBuf,
}

impl<'network> Device<'network> {
    pub(super) fn new(machine: &Machine, interface: &'network str) -> Self { Self { machine: machine.root(), interface, folder: Path::new("/etc/wireguard").join(interface) } }

    // --- [KEYS]

    pub(super) async fn registered(&self) -> Result<Option<Registration>, MachineError> {
        const READ: &str = r#"
            test ! -e "$1/member" || {
                cat -- "$1/member" && wg pubkey <"$1/key" || exit
                test ! -e "$1/next" || wg pubkey <"$1/next"
            }"#;
        let parse = |reply: &str| {
            let Some((member, keys)) = reply.split_once('\n') else { return reply.is_empty().then_some(None) };
            let (request, name) = member.split_once(' ')?;
            let keys = keys.lines().map(identity).collect::<Option<Vec<_>>>()?;
            Some(Some(Registration { name: name.to_owned(), request: request.parse().ok()?, keys: NEVec::try_from_vec(keys)? }))
        };
        self.machine.parse("membership in WireGuard", shell(READ).args([&self.folder]), parse).await
    }

    pub(super) async fn register(&self, name: &str, request: Uuid) -> Result<(), MachineError> {
        if self.registered().await?.is_none_or(|registration| registration.request != request) {
            self.prepare_key().await?;
            self.switch_key().await?;
        }
        self.machine.place([(self.folder.join("member"), Content::file(format!("{request} {name}\n"), 0o600))]).await.map(drop)
    }

    pub(super) async fn prepare_key(&self) -> Result<(), MachineError> {
        const GENERATE: &str = r#"
            umask 077
            mkdir -p -- "$1" && touch -- "$1/peers" || exit
            test -s "$1/next" || { wg genkey >"$1/.next" && sync -- "$1/.next" && mv -- "$1/.next" "$1/next" && sync -- "$1"; }"#;
        self.machine.exec(shell(GENERATE).args([&self.folder])).await.map(drop)
    }

    pub(super) async fn switch_key(&self) -> Result<Identity, MachineError> {
        const SWITCH: &str = r#"
            test ! -e "$1/next" || { mv -- "$1/next" "$1/key" && sync -- "$1"; } || exit
            exec wg pubkey <"$1/key""#;
        self.machine.parse("public key of WireGuard", shell(SWITCH).args([&self.folder]), |key| identity(key.trim_ascii())).await
    }

    // --- [INTERFACE]

    pub(super) async fn contacts(&self) -> Result<BTreeMap<Identity, Contact>, MachineError> {
        const READ: &str = r#"peers=$(wg show "$1" dump) && date +%s && printf '%s\n' "$peers" | tail -n +2"#;
        let parse = |reply: &str| {
            let (clock, peers) = reply.split_once('\n')?;
            let now = clock.parse::<u64>().ok()?;
            let contacts = peers.lines().map(|peer| {
                let [key, _, endpoint, addresses, handshake, received, sent, _] = peer.split('\t').map(|field| Some(field).filter(|field| *field != "(none)")).collect_array()?;
                let contact = Contact {
                    addresses: addresses.into_iter().flat_map(|addresses| addresses.split(',')).map(|address| address.parse().ok()).collect::<Option<_>>()?,
                    endpoint: endpoint.map(str::parse).transpose().ok()?,
                    last_handshake: Some(handshake?.parse::<u64>().ok()?).filter(|second| *second > 0).map(|second| Duration::from_secs(now.saturating_sub(second))),
                    received: received?.parse().ok()?,
                    sent: sent?.parse().ok()?,
                };
                Some((identity(key?)?, contact))
            });
            contacts.collect()
        };
        self.machine.parse("peers of WireGuard", shell(READ).args([self.interface]), parse).await
    }

    pub(super) async fn start(&self, settings: impl IntoIterator<Item = String>, connections: impl IntoIterator<Item = (&'static str, String)>) -> Result<(), MeshError> {
        let files = connections.into_iter().chain([("interface.sh", include_str!("interface.sh").to_owned())]);
        self.machine.place(files.map(|(name, text)| (self.folder.join(name), Content::file(text, 0o600)))).await?;
        let start = self.command("start", settings);
        self.machine.exec(&start).await?;
        let (units, unit) = (self.units().await?, self.unit(start));
        units.install(slice::from_ref(&unit)).await?;
        Ok(units.start([&unit]).await?)
    }

    pub(super) fn relay(&self, relayed: &BTreeSet<Ipv4Addr>) -> String {
        let (family, interface) = (Family::Netdev, self.interface);
        let table = relayed.first().map(|_| {
            let forward = format!(r#"ip daddr {{ {} }} fwd ip to ip daddr device "{interface}""#, relayed.iter().format(", "));
            Table { family, name: interface.to_owned(), body: format!("chain ingress {{\ntype filter hook ingress device \"{interface}\" priority filter;\n{forward}\n}}") }
        });
        format!("add table {family} {interface}\ndelete table {family} {interface}\n{}", table.iter().format(""))
    }

    pub(super) async fn remove(&self) -> Result<(), MeshError> {
        const FORGET: &str = r#"
            test ! -e "$2" || sh "$2" stop || exit
            test ! -e "$1" || find "$1" -mindepth 1 ! -name member -delete && rm -rf -- "$1""#;
        self.units().await?.remove([self.unit_name()]).await?;
        self.machine.exec(shell(FORGET).args([&self.folder, &self.script()])).await?;
        Ok(())
    }

    fn script(&self) -> PathBuf { self.folder.join("interface.sh") }

    fn command(&self, action: &str, settings: impl IntoIterator<Item = String>) -> NEVec<String> {
        let words = [self.script().display().to_string(), action.to_owned()];
        NEVec::from(("sh".to_owned(), words.into_iter().chain(settings).collect()))
    }

    // --- [BOOT]

    fn units(&self) -> BoxFuture<'_, Result<Units, ServiceError>> { Box::pin(Units::connect(&self.machine, Scope::System)) }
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
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn identity(key: &str) -> Option<Identity> { STANDARD.decode(key).is_ok_and(|bytes| bytes.len() == 32).then(|| Identity { id: key.to_owned(), immutable: key.to_owned() }) }
