use core::iter;
use core::net::{IpAddr, SocketAddr};
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use futures::future::OptionFuture;
use itertools::Itertools;
use nonempty_collections::NEBTreeSet;
use serde::{Deserialize, Serialize};
use url::Host;
use uuid::Uuid;
use zirbana_machine::commands::shell;
use zirbana_machine::facts::Distribution;
use zirbana_machine::files::Content;
use zirbana_machine::packages::PackageManager;
use zirbana_machine::{Machine, MachineError};
use zirbana_service_manager::ActiveState;
use zirbana_service_manager::supervision::Scope;
use zirbana_service_manager::units::{DropIn, UnitName, UnitType, Units};

use self::record::{Directory, Disk, EXPORTS, Record, SETTINGS};
use crate::errors::ServerError;
use crate::export::{Authentication, Export, Network, Transport, Version};
use crate::handshake::{self, Identity, Role};
use crate::obstacles::{Obstacle, PRIVILEGES, SYSTEMD, offered, unmet};

// --- [MODULES] -------------------------------------------------------------------------

mod exclusion;
mod record;
mod table;

// --- [VALUES] --------------------------------------------------------------------------

pub const PORT: NonZero<u16> = NonZero::new(2049).unwrap();

const SERVER: &str = "nfs-server";
const TRACKER: &str = "nfsdcld";

const LOCK: &str = concat!("/run/lock/", env!("CARGO_PKG_NAME"), ".lock");

// --- [TYPES] ---------------------------------------------------------------------------

// --- [EXPORTS]

#[derive(Debug, Clone)]
pub struct Exports {
    pub directories: BTreeMap<PathBuf, BTreeMap<IpAddr, Access>>,
    pub identity: Option<Identity> = None,
}

impl Exports {
    pub fn export(&self, directory: &Path, host: Host) -> Option<Export> {
        let path = self.directories.get_key_value(directory)?.0.to_str()?.to_owned();
        let encrypted = self.identity.as_ref().map(|identity| Transport::Rpc { authentication: Authentication::Mutual, authority: Some(identity.authorities.clone()) });
        Some(Export { host, path, version: Version::V4_2, transport: encrypted.unwrap_or(Transport::Plain { network: Network::Open }), .. })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Access {
    pub write: bool,
    pub root: bool,
}

// --- [OBSERVATION]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum State {
    Stopped,
    Changed,
    Current,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::EnumString)]
#[strum(serialize_all = "lowercase")]
pub enum Presence {
    Unconfirmed,
    Confirmed,
    Courtesy,
    Expirable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    pub name: String,
    pub presence: Presence,
    pub idle: Duration,
}

impl Session {
    async fn observe(root: &Machine) -> Result<Vec<(PathBuf, IpAddr, Self)>, MachineError> {
        const READ: &str = r#"
            for info in /proc/fs/nfsd/clients/*/info; do
                text=$(cat -- "$info" 2>/dev/null) && printf '%s\0%s\0' "${info%/info}" "$text"
            done
            :"#;
        let clients = root.records::<2>("clients of its NFS server", shell(READ)).await?.into_iter().map(|[folder, text]| {
            let folder = PathBuf::from(OsStr::from_bytes(&folder));
            let client = str::from_utf8(&text).ok().and_then(Self::parse);
            client.map(|(address, session)| (folder.clone(), address, session)).ok_or_else(|| root.malformed(format!("client `{}` of its NFS server", folder.display()), None))
        });
        clients.collect()
    }

    fn parse(text: &str) -> Option<(IpAddr, Self)> {
        let fields = text.lines().filter_map(|line| line.split_once(": ")).collect::<BTreeMap<_, _>>();
        let quoted = |field: &str| fields.get(field)?.strip_prefix('"')?.strip_suffix('"');
        let address = quoted("address")?.parse::<SocketAddr>().ok()?.ip().to_canonical();
        let idle = fields.get("seconds from last renew")?.parse().ok()?;
        Some((address, Self { name: quoted("name")?.to_owned(), presence: fields.get("status")?.parse().ok()?, idle: Duration::from_secs(idle) }))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observation {
    pub directories: BTreeMap<PathBuf, BTreeMap<IpAddr, Access>>,
    pub authentication: Option<Authentication>,
    pub state: State,
    pub sessions: BTreeMap<IpAddr, Vec<Session>>,
    pub exclusions: BTreeMap<String, NEBTreeSet<IpAddr>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn service(name: &str) -> UnitName { UnitName::new(name, UnitType::Service) }

// --- [REQUIREMENTS]

pub async fn obstacles<'desired>(machine: &Machine, owners: impl IntoIterator<Item = (Uuid, Option<&'desired Exports>)>) -> Result<Vec<Obstacle>, ServerError> {
    let (root, owners) = (machine.root(), owners.into_iter().collect());
    let record = Record::read(&root).await?;
    unsuitable(&root, record.as_ref(), &owners).await
}

async fn unsuitable(root: &Machine, record: Option<&Record>, owners: &BTreeMap<Uuid, Option<&Exports>>) -> Result<Vec<Obstacle>, ServerError> {
    let is_encrypted = owners.values().flatten().any(|exports| exports.identity.is_some());
    let host = OptionFuture::from(record.is_none().then(|| unserved(root))).await.transpose()?.unwrap_or_default();
    let encryption = OptionFuture::from(is_encrypted.then(|| handshake::obstacles(root))).await.transpose()?.unwrap_or_default();
    Ok(host.into_iter().chain(apart(root, record, owners).await?).chain(encryption).unique().collect())
}

async fn apart(root: &Machine, record: Option<&Record>, owners: &BTreeMap<Uuid, Option<&Exports>>) -> Result<Vec<Obstacle>, MachineError> {
    let desired = served(owners).flat_map(|(_, clients, authentication, owner)| clients.keys().map(move |client| (*client, authentication, owner))).collect::<BTreeSet<_>>();
    let recorded = record.into_iter().flat_map(|record| record.directories.values());
    let recorded = recorded.flat_map(|directory| directory.clients.keys().map(move |client| (*client, directory.authentication, directory.owner)));
    let (replaced, kept) = recorded.partition::<BTreeSet<_>, _>(|(.., owner)| owners.contains_key(owner));
    let is_apart = |(client, authentication, _): &&(IpAddr, Option<Authentication>, Uuid)| desired.iter().any(|(same, chosen, _)| same == client && chosen != authentication);

    let others = iter::chain(&kept, &desired).filter(is_apart).map(|(client, _, owner)| (*owner, *client)).into_grouping_map().collect::<BTreeSet<_>>();
    let others = others.into_iter().sorted().map(|(owner, clients)| Obstacle::Transport { owner, clients });
    let former = replaced.iter().filter(is_apart).map(|(client, ..)| *client).collect::<BTreeSet<_>>();
    let sessions = Session::observe(root).await?.into_iter().filter(|(_, client, session)| session.presence == Presence::Confirmed && former.contains(client));
    let connected = Some(sessions.map(|(_, client, _)| client).collect::<BTreeSet<_>>()).filter(|clients| !clients.is_empty());
    Ok(others.chain(connected.map(|clients| Obstacle::Connected { clients })).collect())
}

async fn unserved(root: &Machine) -> Result<Vec<Obstacle>, MachineError> {
    const KERNEL: &str = r#"
        grep -qw nfsd /proc/filesystems || modprobe --dry-run --quiet nfsd ||
            { test ! -d "/lib/modules/$(uname -r)" && unshare --mount mount -t nfsd nfsd /mnt; }"#;
    const EXPORTED: &str = "! findmnt --noheadings --output FSTYPE,OPTIONS / | grep -v nfs_export=on | grep -q ^overlay";
    const OLDEST: [u64; 3] = [2, 6, 3];
    let checks = [(SYSTEMD, Obstacle::Systemd), (PRIVILEGES, Obstacle::Privileges), (KERNEL, Obstacle::Module { module: "nfsd".to_owned() }), (EXPORTED, Obstacle::Overlay)];
    let (unmet, offer, exports) = tokio::join!(unmet(root, checks), offered(root, package), foreign_exports(root));
    let package = match offer? {
        Err(obstacle) => Some(obstacle),
        Ok((package, version)) => (release(&version).as_slice() < OLDEST.as_slice()).then(|| Obstacle::Release { package, version, oldest: OLDEST.iter().format(".").to_string() }),
    };
    Ok(unmet?.into_iter().chain(package).chain(exports?.map(|file| Obstacle::Exports { file })).collect())
}

const fn package(manager: PackageManager) -> &'static str {
    match manager {
        PackageManager::Apt | PackageManager::Zypper => "nfs-kernel-server",
        PackageManager::Apk | PackageManager::Dnf | PackageManager::Pacman => "nfs-utils",
    }
}

async fn foreign_exports(root: &Machine) -> Result<Option<PathBuf>, MachineError> {
    const FIND: &str = r#"
        for file in /etc/exports /etc/exports.d/*.exports; do
            test "$file" != "$1" && grep -Eqsv '^[[:space:]]*(#|$)' -- "$file" && printf '%s' "$file" && break
        done
        :"#;
    let file = root.exec(shell(FIND).args([EXPORTS])).await?;
    Ok((!file.is_empty()).then(|| OsStr::from_bytes(&file).into()))
}

fn release(version: &str) -> Vec<u64> {
    let upstream = version.split_once(':').map_or(version, |(_, version)| version);
    upstream.split(|character: char| !character.is_ascii_digit()).map_while(|part| part.parse().ok()).collect()
}

// --- [CHANGES]

pub async fn reconcile<'desired>(machine: &Machine, owners: impl IntoIterator<Item = (Uuid, Option<&'desired Exports>)>, within: Duration) -> Result<(), ServerError> {
    let owners = owners.into_iter().map(|(owner, desired)| (owner, desired.filter(|desired| !desired.directories.is_empty()))).collect::<BTreeMap<_, _>>();
    let root = machine.root();
    let change = async { change(&root, Record::read(&root).await?.as_ref(), &owners, within).await };
    root.while_locked(LOCK, change).await?
}

async fn change(root: &Machine, former: Option<&Record>, owners: &BTreeMap<Uuid, Option<&Exports>>, within: Duration) -> Result<(), ServerError> {
    let is_own = |directory: &Directory| owners.contains_key(&directory.owner);
    let recorded = former.map_or_default(|former| former.directories.clone());
    let (leaving, staying) = recorded.into_iter().partition::<BTreeMap<_, _>, _>(|(_, directory)| is_own(directory));
    let desired = served(owners).collect::<Vec<_>>();
    if leaving.is_empty() && desired.is_empty() {
        return Ok(());
    }
    let obstacles = unsuitable(root, former, owners).await?;
    obstacles.is_empty().ok_or_else(|| ServerError::Obstacles { host: root.host().into_owned(), obstacles })?;
    let disks = locate(root, &desired.iter().map(|(path, ..)| path.as_path()).collect::<Vec<_>>()).await?;
    let is_serving = !disks.is_empty();
    let located = iter::zip(desired, disks).map(|((path, clients, authentication, owner), disk)| (path.clone(), Directory { owner, disk, authentication, clients: clients.clone() }));
    let directories = located.into_iter().try_fold(staying, |mut directories, (path, directory)| {
        directories.try_insert(path, directory).map_err(|taken| ServerError::Owned { directory: taken.entry.key().clone(), owner: taken.entry.get().owner })?;
        Ok::<_, ServerError>(directories)
    })?;

    let (record, attached) = Record::derive(root, former, directories).await?;
    (!is_serving || attached.contains(&record.clients.disk)).ok_or_else(|| record.detached(&record.clients.disk))?;
    let clients = former.map_or(&record.clients, |former| &former.clients).clone();
    let underway = Record { clients, directories: iter::chain(leaving, record.directories.clone()).collect(), exclusions: record.exclusions.clone() };
    root.place([underway.file(root)?]).await?;
    let identities = owners.iter().map(|(owner, exports)| (*owner, exports.and_then(|exports| exports.identity.as_ref())));
    let (presented, withdrawn) = identities.partition::<Vec<_>, _>(|(_, identity)| identity.is_some());
    handshake::reconcile(root, Role::Server, presented, within).await?;
    if record.directories.is_empty() {
        uninstall(root).await?;
    } else {
        install(root, former, &record, &attached, within).await?;
    }
    Table::refresh(root).await?.difference(&record, former, is_own).map_or(Ok(()), Err)?;
    handshake::reconcile(root, Role::Server, withdrawn, within).await?;
    root.place([record.file(root)?]).await?;
    Ok(())
}

fn served<'desired>(owners: &'desired BTreeMap<Uuid, Option<&Exports>>) -> impl Iterator<Item = (&'desired PathBuf, &'desired BTreeMap<IpAddr, Access>, Option<Authentication>, Uuid)> {
    let desired = owners.iter().flat_map(|(owner, exports)| exports.iter().map(move |exports| (*owner, *exports)));
    desired.flat_map(|(owner, exports)| exports.directories.iter().map(move |(path, clients)| (path, clients, exports.identity.as_ref().map(|_| Authentication::Mutual), owner)))
}

async fn install(root: &Machine, former: Option<&Record>, next: &Record, attached: &BTreeSet<Disk>, within: Duration) -> Result<(), ServerError> {
    const MOVE: &str = r#"
        mkdir -p -m 700 -- "${1%/*}" || exit
        test "$1" != "$2" && test -d "$2" || exec mkdir -p -m 700 -- "$1"
        rm -rf -- "$1.new" && cp -a -- "$2" "$1.new" && sync --file-system -- "$1.new" && rm -rf -- "$1" && mv -- "$1.new" "$1" && exec rm -rf -- "$2""#;
    const LABEL: &str = r#"test ! -d /sys/fs/selinux || exec chcon --recursive --reference=/var/lib/nfs/nfsdcld -- "$1""#;
    let (units, [server, tracker]) = (Units::connect(root, Scope::System).await?, [SERVER, TRACKER].map(service));
    let (disk, settings) = (&next.clients.disk, next.settings());
    let is_attached = attached.contains(disk);
    if is_attached && !root.are_placed([&settings]).await? {
        let source = former.map(|former| &former.clients.disk).filter(|former| attached.contains(*former)).map_or_default(Disk::clients);
        units.stop([&server, &tracker]).await?;
        root.exec(shell(MOVE).args([disk.clients(), source])).await?;
    }
    units.install(&next.drop_ins()).await?;
    root.place(iter::chain([settings, next.exports()], is_attached.then(|| next.clients.scope()))).await?;
    if is_attached {
        let package = Distribution::observe(root).await?.package_manager().map(package);
        OptionFuture::from(package.map(|package| root.ensure_program("exportfs", package, within))).await.transpose()?;
        root.exec(shell(LABEL).args([disk.clients()])).await?;
        units.enable([&server]).await?;
        units.start([&server]).await?;
        let superseded = attached.iter().filter(|other| *other != disk).map(Disk::clients);
        root.exec(shell(r#"exec rm -rf -- "$@""#).args(superseded)).await?;
    }
    Ok(())
}

async fn uninstall(root: &Machine) -> Result<(), ServerError> {
    let (units, [server, tracker]) = (Units::connect(root, Scope::System).await?, [SERVER, TRACKER].map(service));
    units.stop([&server, &tracker]).await?;
    units.install(&[server.clone(), tracker].map(|unit| DropIn { name: env!("CARGO_PKG_NAME").to_owned(), unit, .. })).await?;
    root.place([EXPORTS, SETTINGS].map(|path| (PathBuf::from(path), Content::Absent))).await?;
    match foreign_exports(root).await? {
        None => units.disable([&server]).await?,
        Some(_) => units.start([&server]).await?,
    }
    Ok(())
}

async fn locate(root: &Machine, directories: &[&Path]) -> Result<Vec<Disk>, ServerError> {
    #[derive(Deserialize)]
    struct Mounts {
        filesystems: Vec<Mounted>,
    }

    #[derive(Deserialize)]
    struct Mounted {
        uuid: Option<String>,
        target: PathBuf,
    }

    const FIND: &str = r#"
        for directory do
            stat -- "$directory" >/dev/null && target=$(readlink -f -- "$directory") || exit
            mounts=$(findmnt --json --types noautofs --output UUID,TARGET --target "$directory") && printf '%s\0%s\0' "$target" "$mounts" || exit
        done"#;
    let subject = "filesystems of its exported directories";
    let located = root.records::<2>(subject, shell(FIND).args(directories)).await?;
    let disks = iter::zip(directories, located).map(|(directory, [target, mounts])| {
        let target = Path::new(OsStr::from_bytes(&target));
        (target == *directory).ok_or_else(|| ServerError::Linked { directory: directory.to_path_buf(), target: target.to_owned() })?;
        let Mounts { filesystems } = root.decode(subject, &mounts)?;
        let disk = filesystems.into_iter().rev().find_map(|Mounted { uuid, target }| Some(Disk { mount: target, filesystem: uuid?.parse().ok()? }));
        disk.ok_or_else(|| ServerError::Unidentified { directory: directory.to_path_buf() })
    });
    disks.collect()
}

// --- [OBSERVATION]

pub async fn observe(machine: &Machine, owner: Uuid) -> Result<Option<Observation>, ServerError> {
    let root = machine.root();
    let observing = async {
        let Some(record) = Record::read(&root).await? else { return Ok(None) };
        let Some((_, &Directory { authentication, .. })) = record.exported_by(owner).next() else { return Ok(None) };
        let (files, server) = ([record.settings(), record.exports()], service(SERVER));
        let units = Units::connect(&root, Scope::System).await?;
        let identity = OptionFuture::from(authentication.map(|_| handshake::is_current(&root, Role::Server, owner)));
        let (status, table, sessions, are_placed, identity) = tokio::join!(units.status(&server), Table::read(&root), Session::observe(&root), root.are_placed(&files), identity);
        let is_whole = are_placed? && identity.transpose()?.unwrap_or(true) && table?.difference(&record, None, |directory| directory.owner == owner).is_none();
        let state = match status?.active {
            Some(ActiveState::Active) if is_whole => State::Current,
            Some(ActiveState::Active) => State::Changed,
            Some(_) | None => State::Stopped,
        };
        let directories = record.exported_by(owner).map(|(path, directory)| (path.clone(), directory.clients.clone())).collect::<BTreeMap<_, _>>();
        let sessions = sessions?.into_iter().filter(|(_, client, _)| directories.values().any(|clients| clients.contains_key(client)));
        let sessions = sessions.map(|(_, client, session)| (client, session)).into_group_map().into_iter().collect();
        Ok(Some(Observation { directories, authentication, state, sessions, exclusions: record.excluded_by(owner) }))
    };
    root.while_locked(LOCK, observing).await?
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use exclusion::{exclude, lift};
pub(crate) use table::Table;
