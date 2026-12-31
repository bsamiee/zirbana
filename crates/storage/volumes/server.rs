use core::iter;
use core::net::{IpAddr, SocketAddr};
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use futures::future::OptionFuture;
use futures::stream::{self, StreamExt, TryStreamExt};
use itertools::Itertools;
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

use self::record::{Directory, Disk, EXPORTS, Exported, RECORD, Record, SETTINGS};
use self::table::Table;
use crate::errors::{HandshakeError, ServerError};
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
    pub directories: BTreeMap<PathBuf, BTreeMap<IpAddr, Client>>,
    pub security: Security,
}

impl Exports {
    pub fn export(&self, directory: &Path, client: IpAddr) -> Option<Export> {
        let Client { host, .. } = self.directories.get(directory)?.get(&client)?;
        Some(Export { host: host.clone(), path: directory.to_str()?.to_owned(), version: Version::V4_2, transport: self.security.transport(), .. })
    }

    fn clients(&self) -> BTreeSet<IpAddr> { self.directories.values().flat_map(BTreeMap::keys).copied().collect() }

    async fn locate(&self, root: &Machine) -> Result<Exported, ServerError> {
        let directories = stream::iter(&self.directories).then(async |(path, clients)| {
            let disk = locate(root, path).await?;
            Ok::<_, ServerError>((path.clone(), Directory { disk, clients: clients.iter().map(|(address, client)| (*address, client.access)).collect() }))
        });
        Ok(Exported { authentication: self.security.authentication(), directories: directories.try_collect().await? })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Client {
    pub host: Host,
    pub access: Access,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Access {
    pub write: bool,
    pub root: bool,
}

#[derive(Debug, Clone)]
pub enum Security {
    Plain(Network),
    Mutual(Identity),
}

impl Security {
    fn transport(&self) -> Transport {
        match self {
            Self::Plain(network) => Transport::Plain { network: *network },
            Self::Mutual(identity) => Transport::Rpc { authentication: Authentication::Mutual, authority: Some(identity.authorities.clone()) },
        }
    }

    const fn authentication(&self) -> Option<Authentication> {
        match self {
            Self::Plain(_) => None,
            Self::Mutual(_) => Some(Authentication::Mutual),
        }
    }

    const fn identity(&self) -> Option<&Identity> {
        match self {
            Self::Plain(_) => None,
            Self::Mutual(identity) => Some(identity),
        }
    }
}

// --- [OBSERVATION]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
    pub exclusions: Vec<Exclusion>,
}

impl Observation {
    pub fn admits(&self, desired: &Exports) -> bool {
        let clients = |clients: &BTreeMap<IpAddr, Client>| clients.iter().map(|(address, client)| (*address, client.access)).collect();
        self.directories == desired.directories.iter().map(|(directory, admitted)| (directory.clone(), clients(admitted))).collect::<BTreeMap<PathBuf, BTreeMap<IpAddr, Access>>>()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REQUIREMENTS]

pub async fn obstacles(machine: &Machine, owner: Uuid, desired: &Exports) -> Result<Vec<Obstacle>, ServerError> {
    let root = machine.root();
    let record = Record::read(&root).await?;
    unsuitable(&root, record.as_ref(), &[(owner, Some(desired))].into()).await
}

async fn unsuitable(root: &Machine, record: Option<&Record>, owners: &BTreeMap<Uuid, Option<&Exports>>) -> Result<Vec<Obstacle>, ServerError> {
    let is_encrypted = owners.values().flatten().any(|desired| desired.security.identity().is_some());
    let host = OptionFuture::from(record.is_none().then(|| unserved(root))).await.transpose()?.unwrap_or_default();
    let encryption = OptionFuture::from(is_encrypted.then(|| handshake::obstacles(root))).await.transpose()?.unwrap_or_default();
    Ok(host.into_iter().chain(apart(root, record, owners).await?).chain(encryption).unique().collect())
}

async fn apart(root: &Machine, record: Option<&Record>, owners: &BTreeMap<Uuid, Option<&Exports>>) -> Result<Vec<Obstacle>, MachineError> {
    let desired = owners.iter().filter_map(|(owner, desired)| desired.map(|desired| (*owner, desired.security.authentication(), desired.clients()))).collect::<Vec<_>>();
    let recorded = record.into_iter().flat_map(|record| &record.owners).filter(|(owner, _)| !owners.contains_key(*owner));
    let served = recorded.map(|(owner, exported)| (*owner, exported.authentication, exported.clients())).chain(desired.clone()).collect::<Vec<_>>();
    let pairs = desired.iter().cartesian_product(&served).filter(|((owner, own, _), (other, authentication, _))| owner != other && own != authentication);
    let others = pairs.map(|((.., clients), (other, _, beside))| (*other, clients & beside)).filter(|(_, clients)| !clients.is_empty()).map(|(owner, clients)| Obstacle::Transport { owner, clients });
    let former = desired.iter().filter_map(|(owner, authentication, clients)| {
        let exported = record?.owners.get(owner).filter(|exported| exported.authentication != *authentication)?;
        Some(&exported.clients() & clients)
    });
    let former = former.flatten().collect::<BTreeSet<_>>();
    let sessions = OptionFuture::from((!former.is_empty()).then(|| Session::observe(root))).await.transpose()?.unwrap_or_default();
    let is_connected = |client: &IpAddr| sessions.iter().any(|(_, address, session)| address == client && session.presence == Presence::Confirmed);
    let connected = former.into_iter().filter(is_connected).collect::<BTreeSet<_>>();
    let connected = iter::once(connected).filter(|clients| !clients.is_empty()).map(|clients| Obstacle::Connected { clients });
    Ok(others.chain(connected).collect())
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
    let (root, owners) = (machine.root(), owners.into_iter().map(|(owner, desired)| (owner, desired.filter(|desired| !desired.directories.is_empty()))).collect::<BTreeMap<_, _>>());
    if owners.is_empty() {
        return Ok(());
    }
    let is_withdrawal = owners.values().all(Option::is_none);
    let change = async {
        match Record::read(&root).await? {
            None if is_withdrawal => Ok(()),
            Some(former) if is_withdrawal && owners.keys().all(|owner| !former.owners.contains_key(owner)) => Ok(()),
            Some(former) if is_withdrawal && former.owners.keys().all(|owner| owners.contains_key(owner)) => end(&root, &former, &owners, within).await,
            former => change(&root, former.as_ref(), &owners, within).await,
        }
    };
    root.while_locked(Path::new(LOCK), change, ServerError::from).await
}

async fn change(root: &Machine, former: Option<&Record>, owners: &BTreeMap<Uuid, Option<&Exports>>, within: Duration) -> Result<(), ServerError> {
    let obstacles = unsuitable(root, former, owners).await?;
    obstacles.is_empty().ok_or_else(|| ServerError::Obstacles { host: root.host().into_owned(), obstacles })?;
    let desired = owners.iter().filter_map(|(owner, desired)| desired.map(|desired| (*owner, desired))).collect::<BTreeMap<_, _>>();
    let located = stream::iter(&desired).then(async |(owner, desired)| Ok::<_, ServerError>((*owner, desired.locate(root).await?)));
    let located = located.try_collect::<BTreeMap<_, _>>().await?;
    let recorded = former.map_or_default(|former| former.owners.clone());
    let next = recorded.iter().filter(|(owner, _)| !owners.contains_key(*owner)).map(|(owner, exported)| (*owner, exported.clone())).chain(located.clone()).collect::<BTreeMap<_, _>>();
    let conflict = located.iter().cartesian_product(&next).filter(|((owner, _), (other, _))| owner != other).find_map(|((_, exported), (other, beside))| {
        let directory = beside.directories.keys().find(|directory| exported.directories.contains_key(*directory))?;
        Some((*other, directory.clone()))
    });
    conflict.map_or(Ok(()), |(owner, directory)| Err(ServerError::Owned { directory, owner }))?;

    let (record, attached) = Record::derive(root, former, next).await?;
    (located.is_empty() || attached.contains(&record.clients.disk)).ok_or_else(|| record.detached(&record.clients.disk))?;
    let touched = located.iter().map(|(owner, exported)| {
        let before = recorded.get(owner).map_or_default(|before| before.directories.clone());
        (*owner, Exported { directories: before.into_iter().chain(exported.directories.clone()).collect(), ..exported.clone() })
    });
    let touched = touched.collect::<BTreeMap<_, _>>();
    let clients = former.map_or(&record.clients, |former| &former.clients).clone();
    let underway = recorded.into_iter().chain(touched.clone()).collect();
    root.place([Record { clients, owners: underway, exclusions: record.exclusions.clone() }.file(root)?]).await?;
    stream::iter(desired).map(Ok).try_for_each(async |(owner, desired)| handshake::reconcile(root, Role::Server, owner, desired.security.identity(), within).await).await?;
    let table = install(root, former, &record, &attached, within).await?;
    former.map_or(Ok(()), |former| table.require_withdrawn(former, &record))?;
    table.require_closed(&record, touched.values().flat_map(|exported| &exported.directories))?;
    table.require_open(&record, |path| located.values().any(|exported| exported.directories.contains_key(path)))?;
    forget(root, owners, within).await?;
    root.place([record.file(root)?]).await?;
    Ok(())
}

async fn end(root: &Machine, former: &Record, owners: &BTreeMap<Uuid, Option<&Exports>>, within: Duration) -> Result<(), ServerError> {
    let table = uninstall(root).await?;
    table.require_withdrawn(former, &Record { owners: BTreeMap::new(), ..former.clone() })?;
    forget(root, owners, within).await?;
    root.place([(PathBuf::from(RECORD), Content::Absent)]).await?;
    Ok(())
}

async fn forget(root: &Machine, owners: &BTreeMap<Uuid, Option<&Exports>>, within: Duration) -> Result<(), HandshakeError> {
    let leaving = owners.iter().filter(|(_, desired)| desired.is_none()).map(|(owner, _)| Ok(*owner));
    stream::iter(leaving).try_for_each(async |owner| handshake::reconcile(root, Role::Server, owner, None, within).await).await
}

async fn install(root: &Machine, former: Option<&Record>, next: &Record, attached: &BTreeSet<Disk>, within: Duration) -> Result<Table, ServerError> {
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
    units.override_units(env!("CARGO_PKG_NAME"), &next.drop_ins()).await?;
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
    Ok(Table::refresh(root).await?)
}

async fn uninstall(root: &Machine) -> Result<Table, ServerError> {
    let (units, [server, tracker]) = (Units::connect(root, Scope::System).await?, [SERVER, TRACKER].map(service));
    units.stop([&server, &tracker]).await?;
    units.override_units(env!("CARGO_PKG_NAME"), &[server.clone(), tracker].map(|unit| DropIn { unit, .. })).await?;
    root.place([EXPORTS, SETTINGS].map(|path| (PathBuf::from(path), Content::Absent))).await?;
    match foreign_exports(root).await? {
        None => units.disable([&server]).await?,
        Some(_) => units.start([&server]).await?,
    }
    Ok(Table::refresh(root).await?)
}

async fn locate(root: &Machine, directory: &Path) -> Result<Disk, ServerError> {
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
        stat -- "$1" >/dev/null && target=$(readlink -f -- "$1") || exit
        mounts=$(findmnt --json --types noautofs --output UUID,TARGET --target "$1") && printf '%s\0%s\0' "$target" "$mounts""#;
    let subject = "filesystem of an exported directory";
    let [target, mounts] = root.record(subject, shell(FIND).args([directory])).await?;
    let target = Path::new(OsStr::from_bytes(&target));
    (target == directory).ok_or_else(|| ServerError::Linked { directory: directory.to_owned(), target: target.to_owned() })?;
    let Mounts { filesystems } = root.decode(subject, &mounts)?;
    let disk = filesystems.into_iter().rev().find_map(|Mounted { uuid, target }| Some(Disk { mount: target, filesystem: uuid?.parse().ok()? }));
    disk.ok_or_else(|| ServerError::Unidentified { directory: directory.to_owned() })
}

fn service(name: &str) -> UnitName { UnitName::new(name, UnitType::Service) }

// --- [OBSERVATION]

pub async fn observe(machine: &Machine, owner: Uuid) -> Result<Option<Observation>, ServerError> {
    let root = machine.root();
    let observing = async {
        let Some(record) = Record::read(&root).await? else { return Ok(None) };
        let Some(Exported { authentication, directories }) = record.owners.get(&owner) else { return Ok(None) };
        let (files, server) = ([record.settings(), record.exports()], service(SERVER));
        let units = Units::connect(&root, Scope::System).await?;
        let identity = OptionFuture::from(authentication.map(|_| handshake::is_current(&root, Role::Server, owner)));
        let (status, table, sessions, are_placed, identity) = tokio::join!(units.status(&server), Table::read(&root), Session::observe(&root), root.are_placed(&files), identity);
        let is_whole = are_placed? && identity.transpose()?.unwrap_or(true) && table?.missing(&record, |path| directories.contains_key(path)).is_none();
        let state = match status?.active {
            Some(ActiveState::Active) if is_whole => State::Current,
            Some(ActiveState::Active) => State::Changed,
            Some(_) | None => State::Stopped,
        };
        let clients = directories.values().flat_map(|directory| directory.clients.keys()).collect::<BTreeSet<_>>();
        let sessions = sessions?.into_iter().filter(|(_, client, _)| clients.contains(client)).map(|(_, client, session)| (client, session)).into_group_map();
        let exclusions = record.exclusions.values().filter(|exclusion| directories.values().any(|directory| directory.disk.filesystem == exclusion.filesystem()));
        Ok(Some(Observation {
            directories: directories.iter().map(|(path, directory)| (path.clone(), directory.clients.clone())).collect(),
            authentication: *authentication,
            state,
            sessions: sessions.into_iter().collect(),
            exclusions: exclusions.cloned().collect(),
        }))
    };
    root.while_locked(Path::new(LOCK), observing, ServerError::from).await
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use exclusion::exclude;
pub use record::Exclusion;
