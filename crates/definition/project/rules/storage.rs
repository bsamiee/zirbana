use std::collections::BTreeSet;

use itertools::Itertools;

use crate::backups::{ArchiveDeletion, Backups, BaseBackups};
use crate::declaration::Check;
use crate::environment::Environment;
use crate::errors::{Refusal, Site, Subject, circular, repeated};
use crate::filesystem::{SharedFilesystem, Source};
use crate::hosting::{ComputeTargets, HostedService, Instance, Workload};
use crate::machine::Machine;
use crate::machine::assets::{Asset, AssetReferences, AssetSite, Disk, DiskSnapshot, SnapshotSource};
use crate::program::{Program, ProgramKind};
use crate::provider::{CompatibleBucket, Offering, Store, aws, azure, google};
use crate::reference::{Address, Id, Kind, Origin};
use crate::resource::Request;
use crate::values::View;
use crate::volume::{Access, Storage, Volume};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn check(view: View<'_>, environment: &Environment) -> Vec<Refusal> {
    let copies = view.rows::<Disk>().filter_map(|(at, disk)| Some((Address::from(&disk.id), Address::from(disk.snapshot.as_ref()?), Some(at.key("snapshot")))));
    let captured = view.rows::<DiskSnapshot>().filter_map(|(at, snapshot)| {
        let SnapshotSource::Disk(disk) = &snapshot.source else { return None };
        Some((Address::from(&snapshot.id), Address::from(disk), Some(at.key("source"))))
    });
    let slots = view.rows::<Disk>().filter(|(_, disk)| !disk.detached).filter_map(|(at, disk)| Some(((&disk.on, disk.slot.as_ref()?), at.key("slot"))));
    let served = view.rows::<SharedFilesystem>();
    let served = served.filter_map(|(at, filesystem)| if let Source::Nfs { disk } = &filesystem.source { Some((disk, at.keys(&["source", "nfs", "disk"]))) } else { None });
    circular(&copies.chain(captured).collect_vec(), "is made from")
        .into_iter()
        .chain(repeated(slots, |(machine, _)| format!("another disk is attached to `{machine}` at this slot")))
        .chain(repeated(served, |disk| format!("another shared filesystem already serves `{disk}`. Put the volumes of both there")))
        .chain(environment.backup.iter().flat_map(|backups| backups.check(&view.site().key("backup"), view)))
        .collect()
}

pub(super) fn check_mounts(view: View<'_>, running: &[Program<'_>]) -> Vec<Refusal> {
    let servers = view.rows::<Instance>().filter_map(|(at, instance)| Some((at.key("volume"), instance.volume.as_ref()?)));
    let twice = repeated(servers.clone().map(|(at, volume)| (volume, at)), |volume| format!("another instance already stores its data in `{volume}`"));
    let programs = running.iter().filter(|program| view.environment.is_some() || !matches!(program.kind, ProgramKind::Process(..)));
    twice.into_iter().chain(view.undeclared(programs.flat_map(Program::mounts).chain(servers))).collect()
}

impl<'document> View<'document> {
    pub fn undeclared_mounts(self) -> impl Iterator<Item = Refusal> {
        let processes = self.running().filter(|program| matches!(program.kind, ProgramKind::Process(..)));
        self.undeclared(processes.flat_map(|program| program.mounts()))
    }

    fn undeclared(self, mounts: impl Iterator<Item = (Site, &'document Id<{ Kind::Volume }>)>) -> impl Iterator<Item = Refusal> {
        let (place, declared) = (self.site().subject, self.list::<Volume>().iter().map(|volume| &volume.id).collect::<BTreeSet<_>>());
        mounts.filter(move |(_, volume)| !declared.contains(volume)).map(move |(at, volume)| at.refuse(format!("no `{volume}` is declared in {place}")))
    }

    fn mounted_disk(self, id: &Id<{ Kind::Disk }>) -> Result<&'document Disk, String> {
        let disk = self.usable::<Disk>(id)?;
        let unmounted = (!disk.is_mounted()).then(|| format!("`{id}` must be attached with a `filesystem` to hold files"));
        unmounted.or_else(|| self.find::<Machine>(&disk.on)?.unserved()).map_or(Ok(disk), Err)
    }

    fn offering(self, asset: Asset<'document>) -> Option<Offering<'document>> {
        let AssetSite { holder, machine, scope } = self.environment?.asset_site(asset)?;
        let offering = machine.capacity.offering()?;
        offering.assets.contains(&holder.address().kind()).then_some(Offering { scope, ..offering })
    }
}

// --- [ASSETS]

impl<T> Check for T
where for<'row> Asset<'row>: From<&'row T>
{
    fn check(&self, at: &Site, view: View<'_>) -> Vec<Refusal> {
        let asset = Asset::from(self);
        let (address, offering, AssetReferences { credential, on, source, .. }) = (asset.address(), view.offering(asset), asset.references());
        let unstated = match asset {
            Asset::Disk(Disk { id, size: None, origin: Origin::Create, .. }) => Some(("size", format!("`{id}` is a new disk. State its size, such as `50 GB`"))),
            Asset::Disk(Disk { id, snapshot: Some(_), origin: Origin::Existing(_) | Origin::Adopt { .. }, .. }) =>
                Some(("snapshot", format!("`{id}` is a disk that exists and holds its own data. Drop `snapshot`"))),
            Asset::Snapshot(DiskSnapshot { id, source: SnapshotSource::Machine(_), origin: Origin::Create, .. }) =>
                Some(("source", format!("`{id}` is a new snapshot, which captures a disk. State a declared disk"))),
            Asset::Disk(_) | Asset::Snapshot(_) | Asset::Address(_) | Asset::Image(_) => None,
        };
        let unheld = on.and_then(|(field, id)| {
            let reason = match view.usable(id) {
                Err(reason) => reason,
                Ok(machine) if offering.is_none() => format!("`{id}` is {}, where the engine manages no {}", machine.capacity, address.kind()),
                Ok(_) => return None,
            };
            Some((field, reason))
        });
        let unmade = source.and_then(|(field, source)| {
            let reason = match view.environment.and_then(|environment| environment.asset(&source)) {
                None => format!("no `{source}` is declared in {}", view.site().subject),
                Some(held) if view.offering(held)?.scope.shares_region(offering?.scope) => return None,
                Some(_) => format!("`{source}` is at another provider, account or location than `{address}`"),
            };
            Some((field, reason))
        });
        let strayed = offering.filter(|held| credential.is_some() && held.scope.credential != credential);
        let strayed = strayed.map(|_| ("credential", format!("`{address}` is in the account of the disk it captures. Drop `credential`")));
        let foreign = asset.attachment().zip(offering).filter(|(machine, held)| view.find(*machine).is_some_and(|stated| stated.capacity.credential_scope() != held.scope.credential));
        let foreign = foreign.map(|(machine, _)| ("credential", format!("`{address}` attaches to `{machine}`, so it is in the account of that machine. Drop `credential`")));
        let options = asset.provider_options().into_iter().filter(|(_, option)| offering.is_some_and(|offering| !offering.options.contains(option)));
        let options = options.map(|(field, option)| (field, format!("`{address}` states {option}, which its provider does not take")));
        let faults = [unstated, unheld, unmade, strayed, foreign].into_iter().flatten().chain(options);
        faults.map(|(field, reason)| at.key(field).refuse(reason)).collect()
    }
}

// --- [FILESYSTEMS]

impl SharedFilesystem {
    pub(crate) fn check(&self, at: &Site, view: View<'_>) -> impl Iterator<Item = Refusal> + use<> {
        let Self { id, source, .. } = self;
        let at = at.key("source");
        let unmeasured = || Some(format!("`{id}` is a new filesystem. State its `size`, such as `1 TiB`"));
        let (path, reason): (&[&str], _) = match source {
            Source::Nfs { disk } => (&["nfs", "disk"], view.mounted_disk(disk).err()),
            Source::AwsEfs(aws::Efs { zone: Some(zone), subnets, .. }) if subnets.len() > 1 => (&["aws.efs", "subnets"], Some(format!("`{id}` is in `{zone}` alone, which takes one subnet"))),
            Source::AzureFiles(azure::Files { size: None, origin: Origin::Create, .. }) => (&["azure.files"], unmeasured()),
            Source::GoogleFilestore(google::Filestore { size: None, origin: Origin::Create, .. }) => (&["google.filestore"], unmeasured()),
            Source::NfsExport { .. } | Source::AwsEfs(_) | Source::AzureFiles(_) | Source::GoogleFilestore(_) => (&[], None),
        };
        reason.map(|reason| at.keys(path).refuse(reason)).into_iter()
    }
}

// --- [VOLUMES]

impl Volume {
    pub(crate) fn check(&self, at: &Site, view: View<'_>) -> impl Iterator<Item = Refusal> + use<> {
        let Self { id, storage, access, size, .. } = self;
        let cluster = if let Some(ComputeTargets::Cluster(cluster)) = view.targets(&Workload::from(id)) { Some(cluster) } else { None };
        let measured = size.and(storage.as_ref()).map(|storage| format!("`{storage}` says how much fits into `{id}`. Leave out `size`"));
        let unmeasured = cluster.filter(|_| storage.is_none() && size.is_none());
        let unmeasured = unmeasured.map(|cluster| format!("`{cluster}` creates no storage of unknown size. State the space for everything `{id}` holds, such as `20 GiB`"));
        let unheld = match (view.environment, storage) {
            (_, None) => None,
            (None, Some(storage)) => Some(format!("Docker holds `{id}` on this computer. Leave out `{storage}`")),
            (Some(_), Some(Storage::Disk(disk))) => view.mounted_disk(disk).err(),
            (Some(_), Some(Storage::Filesystem(filesystem))) => view.usable(filesystem).err(),
        };
        let unreached = self.disk().zip(cluster);
        let unreached = unreached.map(|(disk, cluster)| format!("`{disk}` is attached to a machine, and `{cluster}` runs what mounts `{id}`. State a shared filesystem as `storage`"));
        let server = view.list::<Instance>().iter().find(|instance| instance.volume.as_ref() == Some(id));
        let is_confined = view.environment.is_some() && self.shared_filesystem().is_none() && (storage.is_some() || cluster.is_none());
        let confined = server.map(|server| format!("`{}` stores its data in `{id}`, so one machine alone can mount it. Leave out `access`", server.id));
        let confined = confined.or_else(|| is_confined.then(|| format!("only a shared filesystem opens `{id}` to several machines. State one as `storage`")));
        let confined = confined.filter(|_| *access != Access::SingleMachine);
        at.faults([(&["size"], measured.or(unmeasured)), (&["storage"], unheld), (&["storage"], unreached), (&["access"], confined)])
    }
}

// --- [BACKUPS]

impl Backups {
    fn check(&self, at: &Site, view: View<'_>) -> Vec<Refusal> {
        let Self { store, schedule, continuous, sanitized, branches, lock, deletion } = self;
        let endpoint = if let Store::Compatible(CompatibleBucket { endpoint, .. }) = store { Some(endpoint) } else { None };
        let nested = endpoint.filter(|endpoint| continuous.is_some() && endpoint.as_ref().path() != "/").map(|endpoint| {
            let reason = format!("pgBackRest writes these archives, and it reaches an S3 server without a path alone. `{endpoint}` has one");
            at.key("continuous").refuse(reason).beside(at.keys(&["store", "s3Compatible", "endpoint"]))
        });
        let shared = view.document.state.as_ref().filter(|state| state.shares_bucket(store));
        let shared = shared.map(|_| at.key("store").refuse("the backend keeps its state in this bucket. Backups need another").beside(Site::from(Subject::Backend).key("state")));
        let is_lockable = matches!(store, Store::Aws(_) | Store::Azure(_) | Store::Backblaze(_) | Store::Compatible(_) | Store::Google(_));
        let is_shared = deletion.as_ref().is_some_and(|deletion| store.credential_scope() == Some(&deletion.credential));
        let is_expiring = schedule.or(*sanitized).is_some() || continuous.is_some();
        let pruning = deletion.as_ref().and_then(|ArchiveDeletion { on, .. }| on.as_ref());
        let unshared = branches.as_ref().filter(|offering| !matches!(offering, HostedService::NeonPostgres(_)));
        let base = continuous.map(|continuous| continuous.base_backups).filter(|BaseBackups { every, full }| *full < (*every).into());
        let is_empty = sanitized.is_some() && !view.is_copied();
        let faults = at.faults([
            (&["store"], matches!(store, Store::Postgres(_)).then(|| "a PostgreSQL store holds state alone. Backups need object storage".to_owned())),
            (&["schedule", "within"], schedule.and_then(|schedule| schedule.overlong())),
            (&["continuous", "baseBackups", "full"], base.map(|BaseBackups { every, .. }| format!("is shorter than the {every} between two base backups"))),
            (&["sanitized"], is_empty.then(|| format!("no database, key-value store or bucket in {} states `copies`, so these archives would hold nothing", view.site().subject))),
            (&["sanitized", "within"], sanitized.and_then(|schedule| schedule.overlong())),
            (&["branches"], unshared.map(|offering| format!("{offering} copies a whole server for each preview, and `neon.postgres` alone shares storage with a copy"))),
            (&["lock"], lock.filter(|_| !is_lockable).map(|_| "the selected store does not support an object lock on an individual archive".to_owned())),
            (&["deletion", "credential"], is_shared.then(|| "must name a different credential from the archive writer".to_owned())),
            (&["deletion", "on"], pruning.filter(|_| !is_expiring).map(|machine| format!("nothing here expires that {machine} could remove. State `schedule`, `sanitized` or `continuous`"))),
            (&["deletion", "on"], pruning.and_then(|machine| view.server(machine).err()).map(|reason| format!("{reason}, so it cannot run retention"))),
        ]);
        faults.chain(nested).chain(shared).chain(branches.as_ref().map_or_default(|offering| offering.check(&at.key("branches")))).collect()
    }
}

impl View<'_> {
    pub(super) fn is_copied(self) -> bool { self.apps().flat_map(|app| app.resources.values()).any(Request::is_copied) }
}
