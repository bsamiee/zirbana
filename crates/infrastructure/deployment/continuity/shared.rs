use core::future::ready;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::OnceLock;

use backon::{BackoffBuilder, ExponentialBuilder};
use futures::future::join_all;
use futures::{StreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use tempfile::NamedTempFile;
use tokio::fs::File;
use tokio::io::{AsyncWriteExt, copy};
use tokio::sync::{Mutex, MutexGuard};
use uuid::Uuid;
use zirbana::quantities;
use zirbana::reference::{ComputeTarget, Id, Kind};
use zirbana_backup::{Archive, Expiry, Selection, Versions};
use zirbana_docker::ProjectClient;
use zirbana_docker::containers::pause::Paused;
use zirbana_docker::containers::{Container, State};
use zirbana_machine::Machine;
use zirbana_placement::services::Instance;
use zirbana_ssh::Client;
use zirbana_state::Scope;
use zirbana_volumes::catalog::Volume;
use zirbana_volumes::mounts::Mount;
use zirbana_volumes::{Capture, Summary};

use super::data::{Captured, Contents, Opened, summary};
use super::sources::Sources;
use super::{ArchiveError, Archives, volumes};
use crate::DeploymentError;
use crate::containers::volumes::shared::SharedVolume;
use crate::operator::{Claimed, Operator};
use crate::state::Snapshot;
use crate::state::volumes::{Layout, Published};
use crate::state::work::continuity::Data;
use crate::state::work::duties::ArchiveFolder;
use crate::state::work::filesystems::DiskExport;

// --- [VALUES] --------------------------------------------------------------------------

const PAUSE: Duration = Duration::from_mins(1);

const COPY: Duration = Duration::from_hours(12);

const ATTEMPTS: usize = 2;

const WAITS: ExponentialBuilder =
    ExponentialBuilder::new().with_min_delay(Duration::from_secs(1)).with_max_delay(Duration::from_secs(3)).without_max_times().with_total_delay(Some(Duration::from_secs(70))).with_jitter();

static TURN: Mutex<()> = Mutex::const_new(());

// --- [TYPES] ---------------------------------------------------------------------------

struct Site {
    docker: ProjectClient,
    machine: Machine,
    mount: Mount,
}

struct Halted<'site> {
    site: &'site Site,
    writers: BTreeMap<String, Option<Timestamp>>,
    paused: Paused,
}

impl SharedVolume<'_> {
    // --- [WRITERS]

    async fn client(&self, on: &Id<{ Kind::Machine }>) -> Result<Client, DeploymentError> {
        let machine = self.operator.require(on).map_err(|undeclared| DeploymentError::from(undeclared).at(self.id))?;
        self.operator.client(machine, self.state).await
    }

    async fn server(&self) -> Result<Option<(Machine, &Path)>, DeploymentError> {
        let serving = self.state.file_server(self.filesystem).filter(|on| !self.state.is_down(on.name()));
        let exported = self.state.outputs::<DiskExport>(&self.filesystem.into());
        let Some((on, exported)) = serving.zip(exported) else { return Ok(None) };
        Ok(Some((self.client(on).await?.into(), exported.directory.as_path())))
    }

    async fn sites(&self) -> Result<Vec<Site>, DeploymentError> {
        let Self { operator, state, filesystem, .. } = self;
        let machines = self.recorded.on.iter().filter_map(ComputeTarget::try_as_machine_ref).filter(|on| !state.is_down(on.name()));
        let opening = machines.map(async |on| {
            let client = self.client(on).await?;
            let mount = state.shared_mount(filesystem, on.name())?.clone();
            Ok::<_, DeploymentError>(Site { docker: operator.engine(&client)?, machine: client.into(), mount })
        });
        DeploymentError::collected(join_all(opening).await)
    }

    async fn writers(&self, site: &Site) -> Result<Vec<Container>, DeploymentError> {
        let observed = site.docker.observe().await?;
        let writes = |container: &Container| container.inspection.mounts.iter().flatten().any(|mount| mount.name.as_ref() == Some(&self.recorded.volume) && mount.rw != Some(false));
        Ok(observed.containers.into_iter().filter(writes).collect())
    }

    async fn halt<'site>(&self, sites: &'site [Site]) -> Result<Result<Vec<Halted<'site>>, BTreeSet<String>>, DeploymentError> {
        let looking = sites.iter().map(async |site| Ok::<_, DeploymentError>((site, self.writers(site).await?)));
        let found = DeploymentError::collected(join_all(looking).await)?;
        let paused = found.iter().flat_map(|(_, writers)| writers).filter(|writer| writer.state == State::Paused).map(|writer| writer.name.clone()).collect::<BTreeSet<_>>();
        if !paused.is_empty() {
            return Ok(Err(paused));
        }
        let halting = found.into_iter().map(async |(site, writers)| {
            let running = writers.iter().filter(|writer| writer.is_running()).map(|writer| writer.id.clone()).collect();
            let paused = site.docker.pause(running, Some(PAUSE)).await?;
            Ok::<_, DeploymentError>(Halted { site, writers: writers.into_iter().map(|writer| (writer.id, writer.started)).collect(), paused })
        });
        let (halted, failures): (Vec<_>, Vec<_>) = join_all(halting).await.into_iter().partition_result();
        let missed = halted.iter().flat_map(|halted| halted.paused.missed()).cloned().collect::<BTreeSet<_>>();
        if failures.is_empty() && missed.is_empty() {
            return Ok(Ok(halted));
        }
        let released = join_all(halted.into_iter().map(|Halted { paused, .. }| paused.resume())).await;
        DeploymentError::all(failures.into_iter().chain(released.into_iter().filter_map(Result::err).map(DeploymentError::from))).map(|()| Err(missed))
    }

    async fn standstill<'site>(&self, sites: &'site [Site]) -> Result<(MutexGuard<'static, ()>, Timestamp, Vec<Halted<'site>>), DeploymentError> {
        let mut waits = WAITS.build();
        loop {
            let turn = TURN.lock().await;
            let halted = self.halt(sites).await?;
            let paused = match halted {
                Ok(halted) => return Ok((turn, Timestamp::now(), halted)),
                Err(paused) => paused,
            };
            drop(turn);
            let stays = || {
                let paused = paused.iter().format(" and ");
                self.refuse(format!("has programs that write to it and stay paused: {paused}. Unpause or stop them first. If another backup paused them, repeat this once that has ended"))
            };
            self.operator.run.pause(waits.next().ok_or_else(stays)?).await?;
        }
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
        let first = sites.first().ok_or_else(|| self.refuse("is mounted on no machine that answers"))?;
        let Volume::Data(data) = self.open(&first.machine, &first.mount).await? else { return Err(self.refuse("holds versions")) };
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
                drop(standing.set(self.standstill(&sites).await?));
                Ok::<_, DeploymentError>(())
            };
            let captured = snapshots.capture(Uuid::now_v7(), &writers, PAUSE, COPY, pausing).await;
            let (turn, at, halted) = standing.into_inner().map_or_else(|| (None, Timestamp::now(), Vec::new()), |(turn, at, halted)| (Some(turn), at, halted));
            let resumed = DeploymentError::collected(join_all(halted.into_iter().map(async |halted| self.resumed(halted).await)).await);
            drop(turn);
            let capture = captured?;
            ran = resumed?.into_iter().flatten().collect();
            if ran.is_empty() {
                return Ok((at, capture));
            }
            capture.discard().await?;
        }
        Err(self.refuse(format!("could not be captured whole, as {} ran while its other programs stood still", ran.iter().format(" and "))))
    }

    async fn version(&self, published: Option<Published>) -> Result<(Timestamp, Capture), DeploymentError> {
        let Published { version, .. } = published.ok_or_else(|| self.refuse("has no version yet, so there is nothing to archive"))?;
        let capturing = async |machine: &Machine, mount: &Mount| match self.open(machine, mount).await? {
            Volume::Versions(versions) => Ok((Timestamp::now(), versions.capture(version).await?)),
            Volume::Data(_) => Err(self.refuse("holds one set of files, and no versions")),
        };
        self.operator.with_mount(self.state, self.filesystem, capturing).await
    }
}

// --- [ARCHIVES]

pub(crate) struct ArchivedVersion<'run> {
    archives: Archives<'run>,
    data: Data,
    archive: Archive,
    pub summary: Summary,
}

impl<'run> ArchivedVersion<'run> {
    pub(crate) async fn find(operator: &Operator<'run>, data: Data, state: &Snapshot, selection: &Selection) -> Result<Self, DeploymentError> {
        let archives = Archives::open(operator)?;
        let found = operator.run.bounded(async || Ok::<_, DeploymentError>(archives.repository().await?.select(&data.subject(state), selection).await?)).await?;
        let archive = found.ok_or_else(|| ArchiveError::Missing(Box::new(data.clone())))?;
        let Contents::Volume(summary) = archive.read_description::<Contents>()? else { return Err(ArchiveError::Missing(Box::new(data)).into()) };
        Ok(Self { archives, data, archive, summary })
    }

    pub(crate) async fn download(&self) -> Result<NamedTempFile, DeploymentError> {
        let (_, file) = self.archives.operator.run.bounded(async || self.archives.read(&self.data, &self.archive).await).await?;
        self.archives.finished().await;
        Ok(file)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Operator<'_> {
    pub(super) async fn capture_shared(&self, state: &Snapshot, id: &Id<{ Kind::Volume }>) -> Result<Captured, DeploymentError> {
        if let Some(volume) = self.claimed_volume(state, id, None).await? {
            return Opened::Claim(Box::new(volume)).capture(|_| false, drop).await;
        }
        let shared = SharedVolume::find(self, state, id.name())?;
        let (at, capture) = match shared.recorded.layout() {
            Some(Layout::Versions { published }) => shared.version(published).await?,
            Some(Layout::Files { .. }) | None => Box::pin(shared.data()).await?,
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

    pub(crate) async fn archive_shared_files(&self) -> Result<(), DeploymentError> {
        let Some(schedule) = self.environment.backup.as_ref().and_then(|backup| backup.schedule) else { return Ok(()) };
        let run = &self.run.unlimited();
        let operator = &self.with_run(run);
        let (archives, state) = (Archives::open(operator)?, operator.state().await?);
        let Sources { found, .. } = operator.sources(ArchiveFolder::Backups, &[] as &[Instance], volumes(self.environment), &state, None).await;
        let found = found.iter().filter(|source| source.data.shared(&state).is_some()).filter_map(|source| Some((source.data.owner()?, source))).collect::<Vec<_>>();
        if found.is_empty() {
            return Ok(());
        }
        let archiver = &run.bounded(async || archives.archiver(ArchiveFolder::Backups, Expiry::Scheduled).await).await?;
        let every = Duration::from(quantities::Duration::from(schedule.every));
        let archiving = stream::iter(found).map(async |(owner, source)| {
            let archiving = async {
                let kept = run.bounded(async || Ok::<_, DeploymentError>(archiver.repository.list(Some(&source.subject), Versions::Current).await?)).await?;
                let newest = kept.archives.iter().filter(|archive| archive.expiry == Expiry::Scheduled).max_by_key(|archive| archive.captured);
                let is_due = newest.is_none_or(|archive| match source.data.version(&state) {
                    Some(version) => !archive.read_description::<Contents>().is_ok_and(|contents| contents.holds(version)),
                    None => Timestamp::now().duration_since(archive.captured).unsigned_abs() >= every,
                });
                let saving = async |claimed: &Claimed<'_>| operator.archive(archiver, source, &claimed.state(), Some(claimed.claim)).await.map(drop);
                if is_due { operator.claimed(Scope::write([owner]), format!("archive {owner}"), saving).await } else { Ok(()) }
            };
            archiving.await.err().map(|error| error.at(owner.clone()))
        });
        let failures = archiving.buffered(run.parallel.get()).filter_map(ready).collect::<Vec<_>>().await;
        archiver.repository.finished().await;
        DeploymentError::all(failures)
    }
}
