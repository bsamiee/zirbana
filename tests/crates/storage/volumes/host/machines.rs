use core::fmt::Debug;
use core::net::{IpAddr, Ipv4Addr};
use core::num::NonZero;
use core::{error::Error, iter, time::Duration};
use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};

use futures::stream::{self, StreamExt, TryStreamExt};
use uuid::Uuid;
use zirbana_docker_tests::{Network, SystemContainer, mount_disk, unique_name};
use zirbana_machine::commands::shell;
use zirbana_machine::{Machine, MachineError};
use zirbana_ssh_tests::{Container, launch_systems};
use zirbana_volumes::mounts::{DiskFilesystem, Format, Mount, Source};
use zirbana_volumes::server::{self, Access, Exports};
use zirbana_volumes::{Contents, Export, Host, Kind, Listing, Permissions, Tree, Volume, VolumeError, VolumeRefusal};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const WITHIN: Duration = Duration::from_mins(2);

pub(super) const DIRECTORY: &str = "/mnt/disk/files";

pub(super) const MOUNTPOINT: &str = "/mnt/shared";

const PROGRAM: &str = "/program";

const DISKS: &str = "/srv/disks";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SITES]

#[derive(Debug, Clone)]
pub(super) struct Site {
    pub(super) machine: Machine,
    pub(super) mount: Mount,
}

impl Site {
    pub(super) async fn on_disk(system: &str, format: Format) -> Result<(Container, Self), Box<dyn Error>> {
        let (container, client) = Container::on(system).await?;
        let machine = Machine::from(client).root();
        let (package, create) = match format {
            Format::Ext4 => ("e2fsprogs", ["mkfs.ext4", "-q", "-F"]),
            Format::Xfs => ("xfsprogs", ["mkfs.xfs", "-q", "-f"]),
        };
        let [program, ..] = create;
        machine.ensure_program(program, package, WITHIN).await?;
        let uuid = container.mount_disk(&create, "/mnt")?.parse()?;
        Ok((container, Self { machine, mount: Mount { path: "/mnt".into(), source: Source::Device(DiskFilesystem { uuid, format }) } }))
    }

    pub(super) async fn sh(&self, script: &str, words: &[&Path]) -> Result<String, MachineError> { Ok(self.machine.text(shell(script).args(words)).await?.trim_ascii_end().to_owned()) }

    // --- [VOLUMES]

    pub(super) async fn create<C: Kind>(&self, id: Uuid, owner: u32) -> Result<Volume<C>, VolumeError> { self.mount.create(&self.machine, id, &Permissions { .. }, &owner).await }

    pub(super) async fn open<C: Kind>(&self, id: Uuid) -> Result<Volume<C>, Box<dyn Error>> { Ok(self.mount.volume(&self.machine, id).await?.ok_or("nobody created the volume")?) }

    pub(super) async fn remove(&self, id: Uuid) -> Result<(), VolumeError> { self.mount.remove(&self.machine, id, async |_: Option<u32>| Ok(())).await }

    pub(super) async fn record(&self, id: Uuid) -> Result<Option<(Option<u32>, Option<VolumeRefusal>)>, VolumeError> {
        Ok(self.mount.records(&self.machine).await?.remove(&id).map(|Listing { owner, contents, .. }| (owner, contents.err())))
    }

    pub(super) async fn folders(&self) -> Result<[BTreeSet<PathBuf>; 2], VolumeError> { self.folders_on(&self.machine, &self.mount.path).await }

    pub(super) async fn folders_on(&self, server: &Machine, root: &Path) -> Result<[BTreeSet<PathBuf>; 2], VolumeError> {
        let found = server.text(shell(r#"find "$1/.volumes" -mindepth 1 -maxdepth 2 -type d ! -name '.nfs*' -printf '%P\n'"#).args([root])).await?;
        let volumes = self.mount.records::<u32>(&self.machine).await?.into_iter().filter_map(|(id, Listing { contents, .. })| {
            let folders = match contents.ok()? {
                Contents::Data(data) => data.folders(),
                Contents::Dataset(dataset) => dataset.folders(),
            };
            Some((PathBuf::from(id.to_string()), folders))
        });
        let named = volumes.flat_map(|(volume, folders)| iter::chain([volume.clone()], folders.into_iter().map(move |folder| volume.join(folder.to_string()))));
        Ok([found.lines().map(PathBuf::from).collect(), named.collect()])
    }

    // --- [FILES]

    pub(super) async fn write(&self, files: &Path, text: &str) -> Result<(), MachineError> { self.sh(r#"printf %s "$2" >"$1/entry""#, &[files, Path::new(text)]).await.map(drop) }

    pub(super) async fn entry(&self, files: &Path) -> Result<String, MachineError> { self.sh(r#"cat -- "$1/entry""#, &[files]).await }

    pub(super) async fn tree(&self, text: &str) -> Result<Tree, MachineError> {
        let folder = Path::new("/trees").join(text);
        self.sh(r#"test -d "$1" || { mkdir -p "$1" && printf %s "$2" >"$1/entry"; }"#, &[&folder, Path::new(text)]).await?;
        Ok(Tree::new(self.machine.clone(), folder))
    }

    pub(super) async fn while_mounted<T>(&self, files: &Path, work: impl Future<Output = T>) -> Result<T, MachineError> {
        self.sh(r#"mkdir -p "$2" && mount --bind "$1" "$2""#, &[files, Path::new(PROGRAM)]).await?;
        let output = work.await;
        self.sh(r#"umount "$1""#, &[Path::new(PROGRAM)]).await?;
        Ok(output)
    }
}

// --- [COMPUTERS]

pub(super) struct Computer {
    pub(super) machine: Machine,
    pub(super) system: SystemContainer,
}

impl Computer {
    pub(super) const fn address(&self) -> IpAddr { IpAddr::V4(self.system.address) }

    pub(super) fn sh(&self, script: &str) -> io::Result<String> { self.system.exec(&["sh", "-ec", script], "") }

    pub(super) fn shorten_lease(&self) -> io::Result<()> { self.sh(r"mkdir -p /etc/nfs.conf.d && printf '[nfsd]\nlease-time=10\ngrace-time=10\n' >/etc/nfs.conf.d/lease.conf").map(drop) }

    // --- [DISKS]

    pub(super) async fn format(&self, disk: &str) -> Result<(), Box<dyn Error>> {
        self.machine.ensure_program("mkfs.ext4", "e2fsprogs", WITHIN).await?;
        self.sh(&format!("truncate -s 64M {DISKS}/{disk} && mkfs.ext4 -q {DISKS}/{disk}"))?;
        Ok(self.attach(disk)?)
    }

    pub(super) fn attach(&self, disk: &str) -> io::Result<()> {
        mount_disk(&self.system.container, &format!("{DISKS}/{disk}"), &format!("/mnt/{disk}"))?;
        self.sh(&format!("mkdir -p /mnt/{disk}/files")).map(drop)
    }

    // --- [MOUNTS]

    pub(super) async fn mount(&self, export: &Export) -> Result<(), MachineError> {
        const MOUNT: &str = r#"mkdir -p "$3" && exec timeout 20 mount -t nfs4 -o "$1" "$2" "$3""#;
        let options = export.options(const { NonZero::new(4).unwrap() }).collect::<Vec<_>>().join(",");
        self.machine.exec(shell(MOUNT).args([options, export.source().to_string(), MOUNTPOINT.to_owned()])).await.map(drop)
    }

    pub(super) fn unmount(&self) -> io::Result<String> { self.sh("umount --all --force --lazy --types nfs4") }

    pub(super) async fn share(&self, export: Export) -> Result<Site, VolumeError> {
        let (mount, _) = Mount::share(&self.machine, Path::new(MOUNTPOINT), export, None, WITHIN).await?;
        Ok(Site { machine: self.machine.clone(), mount })
    }
}

pub(super) struct Computers<const COUNT: usize> {
    pub(super) all: [Computer; COUNT],
    pub(super) network: Network,
}

impl<const COUNT: usize> Computers<COUNT> {
    pub(super) async fn launch(hostnames: [&str; COUNT]) -> Result<Self, Box<dyn Error>> {
        const ROOT: &str = "--volume=/system";
        let (network, disks) = (Network::create()?, format!("--volume={}:{DISKS}", unique_name("disks")?));
        let systems = launch_systems(&network, hostnames, &[disks, ROOT.to_owned()]).await?;
        Ok(Self { all: systems.map(|(system, client)| Computer { machine: client.into(), system }), network })
    }

    pub(super) async fn share<const CLIENTS: usize>(&self) -> Result<[Site; CLIENTS], Box<dyn Error>> {
        let [server, clients @ ..] = self.all.as_slice() else { return Err("no machine serves files".into()) };
        let exports = exports(DIRECTORY, clients);
        server.format("disk").await?;
        server::reconcile(&server.machine, [(Uuid::from_u128(1), Some(&exports))], WITHIN).await?;
        let export = export(&exports, DIRECTORY, server.system.address)?;
        let sites = stream::iter(clients).then(async |client| client.share(export.clone()).await).try_collect::<Vec<_>>().await?;
        Ok(sites.try_into().map_err(|_| "a mount is missing")?)
    }

    pub(super) fn service_address(&self) -> Result<Ipv4Addr, Box<dyn Error>> { Ok(self.network.subnet().hosts().next_back().ok_or("the network has no addresses")?) }
}

impl<const COUNT: usize> Drop for Computers<COUNT> {
    fn drop(&mut self) {
        self.all.iter().for_each(|computer| drop(computer.unmount()));
        self.all.iter().for_each(|computer| drop(computer.sh("systemctl stop nfs-server")));
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn exports<'client>(directory: &str, clients: impl IntoIterator<Item = &'client Computer>) -> Exports {
    let clients = clients.into_iter().map(|client| (client.address(), Access { write: true, root: true }));
    Exports { directories: [(directory.into(), clients.collect())].into(), .. }
}

pub(super) fn export(exports: &Exports, directory: &str, server: Ipv4Addr) -> Result<Export, String> {
    exports.export(Path::new(directory), Host::Ipv4(server)).ok_or_else(|| format!("`{directory}` is not exported"))
}

pub(super) async fn losing_power<T>(machine: &Machine, after: usize, work: impl Future<Output = T>) -> Result<Option<T>, Box<dyn Error>> {
    const POWERED: &str = r#"#!/bin/sh
export PATH=/usr/sbin:/usr/bin
{ read -r left </run/left; } 2>/dev/null && printf . >>/run/ran && test "$(stat -c %s /run/ran)" -gt "$left" && exit 1
exec "${0##*/}" "$@""#;
    const LIMIT: &str = r#"
        for program in chmod chown cp exportfs mkdir mv rm sync tar; do
            test -e "/usr/local/sbin/$program" || printf '%s\n' "$2" | install -m 755 /dev/stdin "/usr/local/sbin/$program" || exit
        done
        : >/run/ran && echo "$1" >/run/left"#;
    machine.root().exec(shell(LIMIT).args([after.to_string().as_str(), POWERED])).await?;
    let outcome = work.await;
    let ran = machine.root().text(shell("/usr/bin/rm /run/left && stat -c %s /run/ran")).await?.trim_ascii().parse::<usize>()?;
    Ok((ran <= after).then_some(outcome))
}

pub(super) fn is_in_use<T>(answer: &Result<T, VolumeError>) -> bool { matches!(answer, Err(VolumeError::Volume { refusal: VolumeRefusal::InUse(mounts), .. }) if mounts.contains(Path::new(PROGRAM))) }

pub(super) fn refusal<T: Debug>(answer: Result<T, VolumeError>) -> Result<VolumeRefusal, String> {
    match answer {
        Err(VolumeError::Volume { refusal, .. }) => Ok(refusal),
        answer => Err(format!("{answer:?}")),
    }
}
