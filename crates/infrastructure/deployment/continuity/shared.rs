use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::OnceLock;

use futures::future::join_all;
use itertools::Itertools;
use jiff::Timestamp;
use tempfile::NamedTempFile;
use tokio::fs::File;
use tokio::io::{AsyncWriteExt, copy};
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::quantities;
use zirbana::reference::{Address, ComputeTarget, Id, Kind};
use zirbana_backup::{Archive, Expiry, Selection, Versions};
use zirbana_docker::Docker;
use zirbana_docker::containers::Container;
use zirbana_docker::containers::pause::Paused;
use zirbana_machine::Machine;
use zirbana_ssh::Client;
use zirbana_state::Scope;
use zirbana_volumes::catalog::Volume;
use zirbana_volumes::mounts::Mount;
use zirbana_volumes::{Capture, Summary};

use super::data::{Captured, Contents, Opened, summary};
use super::{ArchiveError, Archives};
use crate::DeploymentError;
use crate::containers::volumes::claims::ClaimedVolume;
use crate::containers::volumes::versions::opened;
use crate::definition::target;
use crate::errors::refused;
use crate::host::ownership::NAMESPACE;
use crate::host::{Host, Run};
use crate::machines::filesystems;
use crate::operator::Operator;
use crate::state::volumes::{Mounts, NamedStorage, NamedVolume, Published};
use crate::state::work::continuity::Data;
use crate::state::work::filesystems::DiskExport;
use crate::state::{Claim, Snapshot};

// --- [VALUES] --------------------------------------------------------------------------

const PAUSE: Duration = Duration::from_mins(1);

const COPY: Duration = Duration::from_hours(12);

const ATTEMPTS: usize = 2;

// --- [TYPES] ---------------------------------------------------------------------------

struct Site {
    docker: Docker,
    machine: Machine,
    mount: Mount,
}

struct Halted<'site> {
    site: &'site Site,
    writers: BTreeMap<String, Option<Timestamp>>,
    paused: Paused,
}

struct Shared<'run> {
    run: &'run Run,
    operator: &'run Operator<'run>,
    state: &'run Snapshot,
    owner: Address,
    volume: &'run NamedVolume,
    filesystem: &'run Id<{ Kind::SharedFilesystem }>,
    directory: Uuid,
}

impl Shared<'_> {
    // --- [WRITERS]

    async fn client(&self, on: &Id<{ Kind::Machine }>) -> Result<Client, DeploymentError> {
        let Self { operator, state, owner, .. } = self;
        let named = operator.environment.ok_or_else(|| refused(owner, "belongs to no named environment"))?;
        let declared = named.machines.iter().find(|machine| machine.id == *on).ok_or_else(|| refused(owner, format!("needs {on}, which is not declared")))?;
        operator.connections(named).client(declared, state).await
    }

    async fn server(&self) -> Result<Option<(Machine, &Path)>, DeploymentError> {
        let serving = filesystems::server(self.state, self.filesystem).filter(|on| !self.state.is_down(on.name()));
        let exported = self.state.outputs::<DiskExport>(&self.filesystem.into());
        let Some((on, exported)) = serving.zip(exported) else { return Ok(None) };
        Ok(Some((self.client(on).await?.into(), exported.directory.as_path())))
    }

    async fn sites(&self) -> Result<Vec<Site>, DeploymentError> {
        let Self { operator, state, filesystem, .. } = self;
        let targets = self.volume.storage.targets();
        let machines = targets.iter().filter_map(ComputeTarget::try_as_machine_ref).filter(|on| !state.is_down(on.name()));
        let opening = machines.map(async |on| {
            let client = self.client(on).await?;
            let mount = filesystems::mounted(state, filesystem, on.name())?.clone();
            Ok::<_, DeploymentError>(Site { docker: operator.engine(&client)?, machine: client.into(), mount })
        });
        DeploymentError::collected(join_all(opening).await)
    }

    async fn writers(&self, site: &Site) -> Result<Vec<Container>, DeploymentError> {
        let observed = site.docker.observe_project(&self.operator.project, self.run.parallel).await?;
        let writes = |container: &Container| container.inspection.mounts.iter().flatten().any(|mount| mount.name.as_ref() == Some(&self.volume.volume) && mount.rw != Some(false));
        Ok(observed.containers.into_iter().filter(writes).collect())
    }

    async fn halted<'site>(&self, site: &'site Site) -> Result<Halted<'site>, DeploymentError> {
        let containers = self.writers(site).await?;
        let running = containers.iter().filter(|container| container.is_running()).map(|container| container.id.clone()).collect();
        let writers = containers.into_iter().map(|container| (container.id, container.started)).collect();
        Ok(Halted { site, writers, paused: site.docker.pause(&NAMESPACE, running, Some(PAUSE)).await? })
    }

    async fn resumed(&self, Halted { site, writers, paused }: Halted<'_>) -> Result<BTreeSet<String>, DeploymentError> {
        let ran = paused.resume().await?;
        let has_started = |container: &Container| container.started.is_some() && writers.get(&container.id) != Some(&container.started);
        let started = self.writers(site).await?.into_iter().filter(has_started).map(|container| container.id);
        Ok(ran.into_iter().chain(started).collect())
    }

    // --- [FILES]

    async fn data(&self) -> Result<(Timestamp, Capture), DeploymentError> {
        let sites = self.sites().await?;
        let first = sites.first().ok_or_else(|| refused(&self.owner, "is mounted on no machine that answers"))?;
        let Volume::Data(data) = opened(&first.machine, &first.mount, (&self.owner, self.directory)).await? else { return Err(refused(&self.owner, "holds versions")) };
        let served = self.server().await?;
        let snapshots = match &served {
            Some((machine, export)) => data.snapshots().at_server(machine, export),
            None => data.snapshots(),
        };
        let writers = sites.iter().map(|site| (&site.machine, &site.mount)).collect::<Vec<_>>();
        for left in snapshots.list().await?.into_values() {
            left.discard().await?;
        }
        let mut ran = BTreeSet::new();
        for _ in 0..ATTEMPTS {
            let standing = OnceLock::new();
            let pausing = async {
                let (halted, failures): (Vec<_>, Vec<_>) = join_all(sites.iter().map(async |site| self.halted(site).await)).await.into_iter().partition_result();
                drop(standing.set((Timestamp::now(), halted)));
                DeploymentError::all(failures)
            };
            let captured = snapshots.capture(Uuid::now_v7(), &writers, PAUSE, COPY, pausing).await;
            let (at, halted) = standing.into_inner().unwrap_or_else(|| (Timestamp::now(), Vec::new()));
            let resumed = DeploymentError::collected(join_all(halted.into_iter().map(async |halted| self.resumed(halted).await)).await);
            let capture = captured?;
            ran = resumed?.into_iter().flatten().collect();
            if ran.is_empty() {
                return Ok((at, capture));
            }
            capture.discard().await?;
        }
        Err(refused(&self.owner, format!("could not be captured whole, as {} ran while its other programs stood still", ran.iter().format(" and "))))
    }

    async fn version(&self, published: Option<Published>) -> Result<(Timestamp, Capture), DeploymentError> {
        let Published { version, .. } = published.ok_or_else(|| refused(&self.owner, "has no version yet, so there is nothing to archive"))?;
        let capturing = async |machine: &Machine, mount: &Mount| match opened(machine, mount, (&self.owner, self.directory)).await? {
            Volume::Versions(versions) => Ok((Timestamp::now(), versions.capture(version).await?)),
            Volume::Data(_) => Err(refused(&self.owner, "holds one set of files, and no versions")),
        };
        filesystems::mounts::with_mount(self.operator, self.state, self.filesystem, capturing).await
    }
}

// --- [ARCHIVES]

pub(crate) struct ArchivedVersion<'project> {
    archives: Archives<'project>,
    data: Data,
    archive: Archive,
    pub summary: Summary,
}

impl<'project> ArchivedVersion<'project> {
    pub(crate) async fn find(
        run: &Run,
        document: &'project Document,
        (environment, host): (&Name, &'project Host),
        (data, state): (Data, &Snapshot),
        selection: &Selection,
    ) -> Result<Self, DeploymentError> {
        let archives = Archives::open(run, document, environment, host).await?;
        let found = run.bounded(async || Ok::<_, DeploymentError>(archives.repository().await?.select(&data.subject(state), selection).await?)).await?;
        let archive = found.ok_or_else(|| ArchiveError::Missing(Box::new(data.clone())))?;
        let Contents::Volume(summary) = archive.read_description::<Contents>()? else { return Err(ArchiveError::Missing(Box::new(data)).into()) };
        Ok(Self { archives, data, archive, summary })
    }

    pub(crate) async fn download(&self, run: &Run) -> Result<NamedTempFile, DeploymentError> {
        let (_, file) = run.bounded(async || self.archives.read(&self.data, &self.archive).await).await?;
        self.archives.finished().await;
        Ok(file)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn capture(run: &Run, operator: &Operator<'_>, state: &Snapshot, (id, volume): (&Id<{ Kind::Volume }>, &NamedVolume)) -> Result<Captured, DeploymentError> {
    if let Some(volume) = ClaimedVolume::of(operator, state, (id, volume), None).await? {
        return Opened::Claim(Box::new(volume)).capture(|_| false, drop).await;
    }
    let owner = Address::from(id);
    let NamedStorage::Shared { filesystem, directory, mounts } = &volume.storage else { return Err(refused(&owner, "is on no shared filesystem")) };
    let shared = Shared { run, operator, state, owner, volume, filesystem, directory: *directory };
    let (at, capture) = match mounts {
        Mounts::Single { .. } | Mounts::Several { .. } => Box::pin(shared.data()).await?,
        Mounts::Versions { published, .. } => shared.version(*published).await?,
    };
    let file = NamedTempFile::new()?;
    let reading = async {
        let (mut archive, mut output) = (capture.read().await?, File::from_std(file.reopen()?));
        copy(&mut archive, &mut output).await?;
        Ok::<_, DeploymentError>(output.flush().await?)
    };
    let read = reading.await;
    let discarded = capture.discard().await;
    read?;
    discarded?;
    Ok(Captured { at, contents: Contents::Volume(summary(file.reopen()?).await?), file })
}

// --- [SCHEDULE]

pub(crate) async fn tick(run: &Run, document: &Document, environment: &Name, host: &Host) -> Result<(), DeploymentError> {
    let named = target::environment(document, environment)?;
    let Some(schedule) = named.backup.as_ref().and_then(|backup| backup.schedule) else { return Ok(()) };
    let volumes = named.volumes.iter().filter(|volume| volume.shared_filesystem().is_some() || !named.clusters.is_empty()).map(|volume| Address::from(&volume.id)).collect::<Vec<_>>();
    if volumes.is_empty() {
        return Ok(());
    }
    let archives = Archives::open(run, document, environment, host).await?;
    let run = &run.unlimited();
    let state = run.bounded(async || archives.operator.state().await).await?;
    let mut failures = Vec::new();
    for owner in &volumes {
        let data = Data::Volume(owner.clone());
        if data.shared(&state).is_none() || !data.covered(&state) {
            continue;
        }
        let archiving = async {
            let subject = data.subject(&state);
            let kept = run.bounded(async || Ok::<_, DeploymentError>(archives.repository().await?.list(Some(&subject), Versions::Current).await?)).await?;
            let newest = kept.archives.iter().filter(|archive| archive.expiry == Expiry::Scheduled).max_by_key(|archive| archive.captured);
            let every = Duration::from(quantities::Duration::from(schedule.every));
            let version = data.version(&state);
            let is_due = newest.is_none_or(|archive| match version {
                Some(version) => !archive.read_description::<Contents>().is_ok_and(|contents| contents.holds(version)),
                None => Timestamp::now().duration_since(archive.captured).unsigned_abs() >= every,
            });
            if is_due {
                let saving = async |claim: &Claim| archives.record(run, (&data, owner), claim, Expiry::Scheduled).await;
                archives.operator.claimed(run, Scope::write([owner]), format_args!("archive {owner}"), saving).await?;
            }
            Ok::<_, DeploymentError>(())
        };
        failures.extend(archiving.await.err().map(|error| error.at(owner.clone())));
    }
    archives.finished().await;
    DeploymentError::all(failures)
}
