use core::net::Ipv4Addr;
use core::num::NonZero;
use core::time::Duration;
use core::{iter, slice};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use itertools::Itertools;
use nonempty_collections::nev;
use sha2::{Digest, Sha256};
use uuid::Uuid;
use zirbana_machine::commands::shell;
use zirbana_machine::facts::{Distribution, storage::MountInfo};
use zirbana_machine::files::{Content, Entry};
use zirbana_machine::packages::PackageManager;
use zirbana_machine::{Machine, MachineError};
use zirbana_service_manager::supervision::{Restart, Scope};
use zirbana_service_manager::units::{Exec, Limit, ServiceUnit, Unit, UnitName, UnitOptions, UnitType, Units};

use super::refused;
use crate::errors::{MountRefusal, VolumeError};
use crate::handshake::{self, Identity, Role, public_authorities};
use crate::server::PORT;
use crate::{Authentication, Export, Host, Transport};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const FILESYSTEM: &str = "nfs4";

const TUNNEL_PORT: u16 = 20049;

// --- [TYPES] ---------------------------------------------------------------------------

impl Export {
    // --- [UNITS]

    pub(super) fn device(&self) -> String {
        match &self.transport {
            Transport::Plain { .. } | Transport::Rpc { .. } => self.source().to_string(),
            Transport::Tunnel { name, authority } => format!("{}:{}", self.tunnel(name, authority.as_deref()).address(), self.path),
        }
    }

    pub(super) fn mount_options(&self) -> Vec<String> {
        const CONNECTIONS: NonZero<u16> = NonZero::new(4).unwrap();
        let tunnel = match &self.transport {
            Transport::Plain { .. } | Transport::Rpc { .. } => Vec::new(),
            Transport::Tunnel { .. } => vec!["noresvport".to_owned(), format!("port={TUNNEL_PORT}")],
        };
        ["hard", "lookupcache=pos"].map(str::to_owned).into_iter().chain(self.options(CONNECTIONS)).chain(tunnel).collect()
    }

    pub(super) fn service(&self) -> Option<UnitName> {
        match &self.transport {
            Transport::Plain { .. } => None,
            Transport::Rpc { .. } => Some(UnitName::new("tlshd", UnitType::Service)),
            Transport::Tunnel { name, authority } => Some(self.tunnel(name, authority.as_deref()).unit().name()),
        }
    }

    const fn tunnel<'export>(&'export self, server_name: &'export str, authority: Option<&'export str>) -> Tunnel<'export> { Tunnel { host: &self.host, server_name, authority } }

    // --- [MOUNT_TABLE]

    pub(super) fn is_source_of(&self, mount: &MountInfo) -> bool { mount.fs_type == FILESYSTEM && mount.mount_source.as_deref().map(Path::new) == Some(Path::new(&self.device())) }

    pub(super) fn other_transport<'table>(&self, mount: &MountInfo, table: impl IntoIterator<Item = &'table MountInfo>) -> Option<MountRefusal> {
        let (expected, reported) = (self.transport.encryption(), mount.super_options.get("xprtsec").and_then(Option::as_deref));
        let is_beside = |other: &&MountInfo| other.fs_type == FILESYSTEM && other.mount_point != mount.mount_point && server(mount).is_some_and(|own| server(other) == Some(own));
        let refusal = || MountRefusal::OtherTransport { expected, holder: table.into_iter().find(is_beside).map(|other| other.mount_point.clone()) };
        (expected.map(|authentication| authentication.to_string()).as_deref() != reported).then(refusal)
    }

    pub(super) fn encryption_of(&self, mount: &MountInfo) -> Option<Authentication> {
        match &self.transport {
            Transport::Tunnel { .. } => self.is_source_of(mount).then_some(Authentication::Server),
            Transport::Plain { .. } | Transport::Rpc { .. } => {
                let reported = mount.super_options.get("xprtsec").and_then(Option::as_deref)?;
                [Authentication::Mutual, Authentication::Server].into_iter().find(|authentication| authentication.to_string() == reported)
            }
        }
    }

    // --- [MACHINE]

    pub(super) async fn prepare(&self, machine: &Machine, path: &Path, owner: Uuid, identity: Option<&Identity>, within: Duration) -> Result<(), VolumeError> {
        let packages = Distribution::observe(machine).await?.package_manager();
        let (client, tunnel) = match packages {
            Some(PackageManager::Apt) => ("nfs-common", "stunnel4"),
            Some(PackageManager::Zypper) => ("nfs-client", "stunnel"),
            Some(PackageManager::Apk | PackageManager::Dnf | PackageManager::Pacman) | None => ("nfs-utils", "stunnel"),
        };
        machine.ensure_program("mount.nfs4", client, within).await?;
        prepare(machine).await?;
        match (&self.transport, identity) {
            (Transport::Plain { .. }, _) => Ok(()),
            (Transport::Rpc { authentication: Authentication::Mutual, .. }, None) => Err(refused(machine, path, MountRefusal::Unidentified)),
            (Transport::Rpc { authentication: Authentication::Server, authority }, _) => Ok(handshake::trust(machine, owner, authority.as_deref(), within).await?),
            (Transport::Rpc { authentication: Authentication::Mutual, authority }, Some(Identity { certificate, authorities })) => {
                let identity = Identity { certificate: certificate.clone(), authorities: iter::chain([authorities], authority).join("\n") };
                Ok(handshake::reconcile(machine, Role::Client, owner, Some(&identity), within).await?)
            }
            (Transport::Tunnel { name, authority }, _) => {
                machine.ensure_program("stunnel", tunnel, within).await?;
                self.tunnel(name, authority.as_deref()).open(machine).await
            }
        }
    }

    pub(super) async fn release(&self, machine: &Machine, owner: Uuid, within: Duration) -> Result<(), VolumeError> {
        match &self.transport {
            Transport::Plain { .. } => Ok(()),
            Transport::Rpc { .. } => Ok(handshake::reconcile(machine, Role::Client, owner, None, within).await?),
            Transport::Tunnel { name, authority } => self.tunnel(name, authority.as_deref()).close(machine).await,
        }
    }
}

// --- [TUNNELS]

struct Tunnel<'export> {
    host: &'export Host,
    server_name: &'export str,
    authority: Option<&'export str>,
}

impl Tunnel<'_> {
    fn digest(&self) -> [u8; 32] { Sha256::digest(self.server_name).0 }

    fn address(&self) -> Ipv4Addr {
        let [second, third, fourth, ..] = self.digest();
        Ipv4Addr::new(127, 64 | (second >> 2), third, fourth)
    }

    fn file(&self, extension: &str) -> PathBuf { Path::new(concat!("/etc/", env!("CARGO_PKG_NAME"))).join(hex::encode(self.digest())).with_extension(extension) }

    fn unit(&self) -> Unit {
        let network = UnitName::new("network-online", UnitType::Target);
        let command = nev!["stunnel".to_owned(), self.file("conf").display().to_string()];
        let name = format!("{}-{}", env!("CARGO_PKG_NAME"), hex::encode(self.digest()));
        let service = ServiceUnit { name, exec_start: vec![Exec::from(command)], restart: Some(Restart::Always), restart_delay: Some(Duration::from_secs(1)), .. };
        let options = UnitOptions { wants: [network.clone()].into(), after: [network].into(), start_limit_interval: Some(Limit::At(Duration::ZERO)), .. };
        Unit { definition: service.into(), options, .. }
    }

    fn settings(&self, authorities: &Path) -> String {
        let Self { host, server_name, .. } = self;
        let server = match host {
            Host::Domain(name) => name.clone(),
            Host::Ipv4(address) => address.to_string(),
            Host::Ipv6(address) => address.to_string(),
        };
        format!(
            "foreground = yes\npid =\n\n[nfs]\nclient = yes\naccept = {}:{TUNNEL_PORT}\nconnect = {server}:{PORT}\ndelay = yes\n\
             sni = {server_name}\ncheckHost = {server_name}\nverifyChain = yes\nCAfile = {}\n",
            self.address(),
            authorities.display()
        )
    }

    async fn open(&self, machine: &Machine) -> Result<(), VolumeError> {
        let own = self.authority.map(|authority| (self.file("pem"), Content::file(authority, 0o644)));
        let authorities = match &own {
            Some((path, _)) => path.clone(),
            None => public_authorities(machine).await?,
        };
        let settings = (self.file("conf"), Content::file(self.settings(&authorities), 0o644));
        let changed = machine.place(iter::once(settings).chain(own)).await?;
        let (unit, manager) = (self.unit(), Units::connect(machine, Scope::System).await?);
        manager.install(slice::from_ref(&unit)).await?;
        let running = match changed.first() {
            None => manager.start([&unit]).await,
            Some(_) => manager.restart([&unit]).await,
        };
        Ok(running?)
    }

    async fn close(&self, machine: &Machine) -> Result<(), VolumeError> {
        let (unit, manager) = (self.unit(), Units::connect(machine, Scope::System).await?);
        let (path, name) = (manager.path(&unit.name()), unit.name().to_string());
        let files = machine.read_folders(path.parent(), "").await?;
        let is_wanted_by = |(file, entry): (&PathBuf, &Entry)| {
            file.extension() == Some(OsStr::new("mount")) && matches!(entry, Entry::File(contents) if contents.windows(name.len()).any(|window| window == name.as_bytes()))
        };
        if files.iter().any(is_wanted_by) {
            return Ok(());
        }
        manager.remove([&unit]).await?;
        Ok(machine.place(["conf", "pem"].map(|extension| (self.file(extension), Content::Absent))).await.map(drop)?)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn server(mount: &MountInfo) -> Option<&str> { mount.super_options.get("addr")?.as_deref() }

pub(crate) async fn identity(machine: &Machine) -> Result<Uuid, MachineError> {
    let own = machine.read(Path::new("/etc/machine-id")).await?.ok_or_else(|| machine.malformed("machine ID", None))?;
    Ok(Uuid::new_v5(&Uuid::NAMESPACE_OID, own.trim_ascii()))
}

async fn prepare(machine: &Machine) -> Result<(), MachineError> {
    const PREPARE: &str = r#"
        modprobe nfsv4 2>/dev/null || :
        delegations=/sys/module/nfsv4/parameters/delegation_watermark
        test ! -w "$delegations" || printf 0 >"$delegations" || exit
        for identifier in /sys/fs/nfs/net/nfs_client/identifier /sys/module/nfs/parameters/nfs4_unique_id; do
            test ! -w "$identifier" || { printf %s "$1" >"$identifier"; exit; }
        done"#;
    let id = identity(machine).await?.to_string();
    let options = Path::new("/etc/modprobe.d").join(env!("CARGO_PKG_NAME")).with_extension("conf");
    machine.place([(options, Content::file(format!("options nfs nfs4_unique_id={id}\noptions nfsv4 delegation_watermark=0\n"), 0o644))]).await?;
    machine.exec(shell(PREPARE).args([id])).await.map(drop)
}
