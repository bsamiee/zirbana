use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;

use crate::backups::Backups;
use crate::environment::Environment;
use crate::errors::{Refusal, Site, Subject, circular, repeated};
use crate::filesystem::Source;
use crate::hosting::{ComputeTargets, Workload};
use crate::machine::assets::{Asset, AssetReferences};
use crate::program::{Program, ProgramKind};
use crate::provider::{Offering, ProviderScope};
use crate::reference::{Address, Id, Kind};
use crate::resource::Request;
use crate::rules::Scope;
use crate::values::{Evaluation, View};
use crate::volume::{Access, Storage, Volume};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn check(scope: &Scope<'_>) -> Vec<Refusal> { check_assets(scope).into_iter().chain(check_filesystems(scope)).chain(check_backups(scope)).collect() }

// --- [ASSETS]

fn check_assets(scope: &Scope<'_>) -> Vec<Refusal> {
    let assets = &scope.environment.assets().map(|asset| (asset.address(), asset)).collect::<BTreeMap<_, _>>();
    let sources = scope.environment.asset_sites().filter_map(|(at, asset)| {
        let (field, source) = asset.references().source?;
        Some((asset.address(), source, Some(at.key(field))))
    });
    let circular = circular(&sources.collect_vec(), "is made from");
    let refused = scope.environment.asset_sites().flat_map(|(at, asset)| {
        let (address, offering) = (asset.address(), offering_for_asset(scope, assets, asset));
        let AssetReferences { credential, on, source, .. } = asset.references();
        let unheld = on.and_then(|(field, id)| {
            let unmanaged = || Some(format!("`{id}` is {}, where the engine manages no {}", scope.machine(id).filter(|_| offering.is_none())?.capacity, address.kind()));
            Some((field, scope.absent(id).or_else(unmanaged)?))
        });
        let unmade = source.and_then(|(field, source)| {
            let reason = match assets.get(&source) {
                None => scope.absent(source)?,
                Some(&held) if held.compatible_with(offering_for_asset(scope, assets, held)?.scope, offering?.scope) => return None,
                Some(_) => format!("`{source}` is at another provider, account or location than `{address}`"),
            };
            Some((field, reason))
        });
        let strayed = offering.filter(|held| credential.is_some() && held.scope.credential != credential);
        let strayed = strayed.map(|_| ("credential", format!("`{address}` is in the account of the disk it captures. Drop `credential`")));
        let foreign = asset.attachment().zip(offering).filter(|(machine, held)| scope.machine(machine).is_some_and(|stated| stated.capacity.credential_scope() != held.scope.credential));
        let foreign = foreign.map(|(machine, _)| ("credential", format!("`{address}` attaches to `{machine}`, so it is in the account of that machine. Drop `credential`")));
        let options = asset.provider_options().into_iter().filter(|(_, option)| offering.is_some_and(|offering| !offering.options.contains(option)));
        let options = options.map(|(field, option)| (field, format!("`{address}` states {option}, which its provider does not take")));
        let faults = [unheld, unmade, strayed, foreign].into_iter().flatten().chain(options);
        faults.map(|(field, reason)| at.key(field).refuse(reason)).chain(asset.check(&at)).collect_vec()
    });
    let slots = scope.site.rows("disks", &scope.environment.disks).filter(|(_, disk)| !disk.detached);
    let slots = slots.filter_map(|(at, disk)| Some(((&disk.on, disk.slot.as_ref()?), at.key("slot"))));
    refused.chain(circular).chain(repeated(slots, |(machine, _)| format!("another disk is attached to `{machine}` at this slot"))).collect()
}

fn offering_for_asset<'document>(scope: &Scope<'document>, assets: &BTreeMap<Address, Asset<'document>>, asset: Asset<'document>) -> Option<Offering<'document>> {
    let holder = if asset.machine().is_some() { asset } else { *assets.get(&asset.dependency()?)? };
    let offering = scope.machine(holder.machine()?)?.capacity.offering()?;
    let credential = holder.credential_scope().or(offering.scope.credential);
    offering.assets.contains(&holder.address().kind()).then_some(Offering { scope: ProviderScope { credential, ..offering.scope }, ..offering })
}

// --- [FILESYSTEMS]

fn check_filesystems(Scope { environment, site, .. }: &Scope<'_>) -> Vec<Refusal> {
    let rows = site.rows("sharedFilesystems", &environment.shared_filesystems);
    let served = rows.clone().filter_map(|(at, filesystem)| if let Source::Nfs { disk } = &filesystem.source { Some((disk, at.keys(&["source", "nfs", "disk"]))) } else { None });
    let unmounted = served.clone().filter_map(|(disk, at)| Some(at.refuse(unmounted_disk(environment, disk)?)));
    let shared = repeated(served, |disk| format!("another shared filesystem already serves `{disk}`. Put the volumes of both there"));
    rows.filter_map(|(at, filesystem)| filesystem.check(&at)).chain(unmounted).chain(shared).collect()
}

fn unmounted_disk(environment: &Environment, id: &Id<{ Kind::Disk }>) -> Option<String> {
    let Some(disk) = environment.disk(id) else { return Some(format!("`{}` holds no `{id}`", environment.id)) };
    let unmounted = (!disk.is_mounted()).then(|| format!("`{id}` must be attached with a `filesystem` to hold files"));
    unmounted.or_else(|| environment.machines.iter().find(|machine| machine.id == disk.on)?.unserved())
}

// --- [VOLUMES]

pub(super) fn check_volumes(evaluation: &Evaluation<'_>) -> Vec<Refusal> {
    let (view, site) = (evaluation.view, &evaluation.site);
    let unfit = site.rows("volumes", view.volumes()).flat_map(|(at, volume)| volume.check(&at).into_iter().chain(check_volume(view, &at, volume)));
    let servers = site.rows("instances", view.instances()).filter_map(|(at, instance)| Some((at.key("volume"), instance.volume.as_ref()?)));
    let twice = repeated(servers.clone().map(|(at, volume)| (volume, at)), |volume| format!("another instance already stores its data in `{volume}`"));
    let programs = evaluation.running().filter(|program| view.environment.is_some() || !matches!(program.kind, ProgramKind::Process(..)));
    unfit.chain(twice).chain(view.undeclared(programs.flat_map(Program::mounts).chain(servers))).collect()
}

fn check_volume(view: View<'_>, at: &Site, Volume { id, storage, access, size, .. }: &Volume) -> impl Iterator<Item = Refusal> + use<> {
    let targets = view.targets(&Workload::from(id));
    let unheld = match (view.environment, storage) {
        (_, None) => None,
        (None, Some(storage)) => Some(format!("Docker holds `{id}` on this computer. Leave out `{storage}`")),
        (Some(environment), Some(Storage::Disk(disk))) => unmounted_disk(environment, disk),
        (Some(environment), Some(Storage::Filesystem(filesystem))) => environment.shared_filesystem(filesystem).is_none().then(|| format!("`{}` holds no `{filesystem}`", environment.id)),
    };
    let unreached = if let (Some(Storage::Disk(disk)), Some(ComputeTargets::Cluster(cluster))) = (storage, targets) {
        Some(format!("`{disk}` is attached to a machine, and `{cluster}` runs what mounts `{id}`. State a shared filesystem as `storage`"))
    } else {
        None
    };
    let confined = match access {
        Access::SingleMachine => None,
        Access::Shared | Access::Versions(_) => {
            let server = view.instances().iter().find(|instance| instance.volume.as_ref() == Some(id));
            let server = server.map(|server| format!("`{}` stores its data in `{id}`, so one machine alone can mount it. Leave out `access`", server.id));
            let is_confined = view.environment.is_some()
                && match storage {
                    Some(Storage::Filesystem(_)) => false,
                    Some(Storage::Disk(_)) => true,
                    None => !matches!(targets, Some(ComputeTargets::Cluster(_))),
                };
            server.or_else(|| is_confined.then(|| format!("only a shared filesystem opens `{id}` to several machines. State one as `storage`")))
        }
    };
    let unmeasured = if let (None, None, Some(ComputeTargets::Cluster(cluster))) = (storage, size, targets) {
        Some(format!("`{cluster}` creates no storage of unknown size. State the space for everything `{id}` holds, such as `20 GiB`"))
    } else {
        None
    };
    at.faults([(&["storage"], unheld), (&["storage"], unreached), (&["access"], confined), (&["size"], unmeasured)])
}

impl<'document> View<'document> {
    pub fn undeclared_mounts(self) -> impl Iterator<Item = Refusal> {
        let processes = self.running().filter(|program| matches!(program.kind, ProgramKind::Process(..)));
        self.undeclared(processes.flat_map(|program| program.mounts()))
    }

    fn undeclared(self, mounts: impl Iterator<Item = (Site, &'document Id<{ Kind::Volume }>)>) -> impl Iterator<Item = Refusal> {
        let (place, declared) = (self.site().subject, self.volumes().iter().map(|volume| &volume.id).collect::<BTreeSet<_>>());
        mounts.filter(move |(_, volume)| !declared.contains(volume)).map(move |(at, volume)| at.refuse(format!("no `{volume}` is declared in {place}")))
    }
}

// --- [BACKUPS]

fn check_backups(scope: &Scope<'_>) -> Vec<Refusal> {
    let Scope { document, environment, site, running, .. } = scope;
    let Some(backups @ Backups { store, sanitized, deletion, .. }) = &environment.backup else { return Vec::new() };
    let at = site.key("backup");
    let shared = document.state.as_ref().filter(|state| state.shares_bucket(store));
    let shared = shared.map(|_| at.key("store").refuse("the backend keeps its state in this bucket. Backups need another").beside(Site::from(Subject::Backend).key("state")));
    let is_empty = sanitized.is_some() && !running.iter().flat_map(|app| app.resources.values()).any(Request::is_copied);
    let unpruned = deletion.as_ref().and_then(|deletion| scope.undeployable(deletion.on.as_ref()?));
    let faults = at.faults([
        (&["sanitized"], is_empty.then(|| format!("no database, key-value store or bucket in `{}` states `copies`, so these archives would hold nothing", environment.id))),
        (&["deletion", "on"], unpruned.map(|reason| format!("{reason}, so it cannot run retention"))),
    ]);
    backups.check(&at).chain(faults).chain(shared).collect()
}
