use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use backon::{BackoffBuilder, ExponentialBuilder};
use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use tempfile::NamedTempFile;
use tokio::fs::File;
use tokio::io::{AsyncWriteExt, copy};
use tokio::sync::{Mutex, MutexGuard};
use uuid::Uuid;
use zirbana::reference::{ComputeTarget, Id, Kind};
use zirbana_backup::{Archive, Expiry, Selection};
use zirbana_docker::ProjectClient;
use zirbana_docker::containers::pause::Paused;
use zirbana_docker::containers::{Container, State};
use zirbana_machine::Machine;
use zirbana_placement::services::Instance;
use zirbana_ssh::Client;
use zirbana_volumes::mounts::Mount;
use zirbana_volumes::{Tree, VersionId};

use super::data::{Captured, Contents, Opened, summary};
use super::{Archives, volumes};
use crate::DeploymentError;
use crate::containers::volumes::shared::SharedVolume;
use crate::operator::Operator;
use crate::state::Snapshot;
use crate::state::volumes::{Layout, Published};
use crate::state::work::continuity::{Data, Selector};
use crate::state::work::duties::ArchiveFolder;
use crate::state::work::filesystems::DiskExport;

// --- [VALUES] --------------------------------------------------------------------------

const PAUSE: Duration = Duration::from_mins(1);

static TURN: Mutex<()> = Mutex::const_new(());

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct ArchivedVersion<'run> {
    archives: Archives<'run>,
    archive: Archive,
    pub version: VersionId,
}

impl<'run> ArchivedVersion<'run> {
    pub(crate) async fn find(operator: &Operator<'run>, data: Data, state: &Snapshot, selection: &Selection) -> Result<Self, DeploymentError> {
        let archives = Archives::holding(operator, Some((&Selector::from(&data), selection))).await?;
        let (archive, contents) = operator.run.bounded(async || archives.find(&data, state, selection).await).await?;
        let version = contents.version().ok_or_else(|| DeploymentError::refused(&data, "its archive holds no version of files"))?;
        Ok(Self { archives, archive, version })
    }

    pub(crate) async fn download(&self) -> Result<NamedTempFile, DeploymentError> {
        let Self { archives, archive, .. } = self;
        let downloading = async || Ok::<_, DeploymentError>(archives.repository().await?.download(archive, NamedTempFile::new()?).await?.file);
        let file = archives.operator.run.bounded(downloading).await?;
        archives.finished().await;
        Ok(file)
    }
}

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

struct Standstill<'site> {
    at: Timestamp,
    halted: Vec<Halted<'site>>,
    turn: MutexGuard<'static, ()>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CAPTURE]

impl Operator<'_> {
    pub(super) async fn capture_shared(&self, state: &Snapshot, id: &Id<{ Kind::Volume }>) -> Result<Captured, DeploymentError> {
        if let Some(volume) = self.claimed_volume(state, id, None).await? {
            return Opened::Claim(Box::new(volume)).capture(|_| false, drop).await;
        }
        let shared = SharedVolume::find(self, state, &id.into())?;
        let file = NamedTempFile::new()?;
        let at = match shared.recorded.layout() {
            Some(Layout::Versions { published }) => shared.archive_version(published, &file).await?,
            Some(Layout::Files { .. }) | None => Box::pin(shared.archive_data(&file)).await?,
        };
        Ok(Captured { at, contents: Contents::Volume(summary(file.reopen()?).await?), file })
    }
}

impl SharedVolume<'_> {
    async fn client(&self, on: &Id<{ Kind::Machine }>) -> Result<Client, DeploymentError> {
        let machine = self.operator.require(on).map_err(|undeclared| DeploymentError::from(undeclared).at(self.id))?;
        self.operator.client(machine, self.state).await
    }

    async fn server(&self) -> Result<Option<(Machine, &Path)>, DeploymentError> {
        let serving = self.state.file_server(self.filesystem).filter(|on| !self.state.target(on.name()).is_down());
        let exported = self.state.outputs::<DiskExport>(&self.filesystem.into());
        let Some((on, exported)) = serving.zip(exported) else { return Ok(None) };
        Ok(Some((self.client(on).await?.into(), exported.directory.as_path())))
    }

    async fn sites(&self) -> Result<Vec<Site>, DeploymentError> {
        let Self { operator, state, filesystem, .. } = self;
        let machines = self.recorded.on.iter().filter_map(ComputeTarget::try_as_machine_ref).filter(|on| !state.target(on.name()).is_down());
        let opening = machines.map(async |on| {
            let client = self.client(on).await?;
            let mount = state.shared_mount(filesystem, on.name())?.clone();
            Ok::<_, DeploymentError>(Site { docker: operator.engine(&client)?, machine: client.into(), mount })
        });
        DeploymentError::settled(opening).await
    }

    async fn writers(&self, site: &Site) -> Result<Vec<Container>, DeploymentError> {
        let observed = site.docker.observe().await?;
        let writes = |container: &Container| container.inspection.mounts.iter().flatten().any(|mount| mount.name.as_ref() == Some(&self.recorded.volume) && mount.rw != Some(false));
        Ok(observed.containers.into_iter().filter(writes).collect())
    }

    async fn halt<'site>(&self, sites: &'site [Site]) -> Result<Result<Vec<Halted<'site>>, BTreeSet<String>>, DeploymentError> {
        let looking = sites.iter().map(async |site| Ok::<_, DeploymentError>((site, self.writers(site).await?)));
        let found = DeploymentError::settled::<_, Vec<_>>(looking).await?;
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

    async fn standstill<'site>(&self, sites: &'site [Site]) -> Result<Standstill<'site>, DeploymentError> {
        const WAITS: ExponentialBuilder =
            ExponentialBuilder::new().with_min_delay(Duration::from_secs(1)).with_max_delay(Duration::from_secs(3)).without_max_times().with_total_delay(Some(Duration::from_secs(70))).with_jitter();
        let mut waits = WAITS.build();
        loop {
            let turn = self.operator.run.bounded(async || Ok::<_, DeploymentError>(TURN.lock().await)).await?;
            let halted = self.halt(sites).await?;
            let paused = match halted {
                Ok(halted) => return Ok(Standstill { at: Timestamp::now(), halted, turn }),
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

    async fn resume(&self, standstill: Option<Standstill<'_>>) -> Result<(Timestamp, BTreeSet<String>), DeploymentError> {
        let Some(Standstill { at, halted, turn: _turn }) = standstill else { return Ok((Timestamp::now(), BTreeSet::new())) };
        let resuming = halted.into_iter().map(async |Halted { site, writers, paused }| {
            let ran = paused.resume().await?;
            let has_started = |container: &Container| container.started.is_some() && writers.get(&container.id) != Some(&container.started);
            let started = self.writers(site).await?.into_iter().filter(has_started).map(|container| container.id);
            Ok::<_, DeploymentError>(ran.into_iter().chain(started).collect::<Vec<_>>())
        });
        Ok((at, DeploymentError::settled::<_, Vec<_>>(resuming).await?.into_iter().flatten().collect()))
    }

    async fn archive_data(&self, file: &NamedTempFile) -> Result<Timestamp, DeploymentError> {
        const COPY: Duration = Duration::from_hours(12);
        const ATTEMPTS: usize = 2;
        let sites = self.sites().await?;
        let first = sites.first().ok_or_else(|| self.refuse("is mounted on no machine that answers"))?;
        let data = self.open::<zirbana_volumes::Data>(&first.machine, &first.mount).await?;
        let mut data = match self.server().await? {
            Some((machine, export)) => data.at_server(&machine, export),
            None => data,
        };
        let writers = sites.iter().map(|site| (&site.machine, &site.mount)).collect::<Vec<_>>();
        for left in data.contents.captures.clone().into_keys() {
            data.discard(left).await?;
        }
        let mut ran = BTreeSet::new();
        for _ in 0..ATTEMPTS {
            let (id, mut standstill) = (Uuid::now_v7(), None);
            let pausing = async {
                standstill = Some(self.standstill(&sites).await?);
                Ok::<_, DeploymentError>(())
            };
            let captured = data.capture(id, &writers, PAUSE, COPY, pausing).await;
            let resumed = self.resume(standstill).await;
            let (tree, (at, left)) = (captured?, resumed?);
            ran = left;
            let saved = OptionFuture::from(ran.is_empty().then(|| save(&tree, file))).await.transpose();
            let discarded = data.discard(id).await;
            let (saved, ()) = (saved?, discarded?);
            if saved.is_some() {
                return Ok(at);
            }
        }
        Err(self.refuse(format!("could not be captured whole, as {} ran while its other programs stood still", ran.iter().format(" and "))))
    }

    async fn archive_version(&self, published: Option<Published>, file: &NamedTempFile) -> Result<Timestamp, DeploymentError> {
        let Published { version, .. } = published.ok_or_else(|| self.refuse("has no version yet, so there is nothing to archive"))?;
        let at = Timestamp::now();
        let finding = async |machine: &Machine, mount: &Mount| Ok(self.open::<zirbana_volumes::Dataset>(machine, mount).await?.tree(version)?);
        save(&self.operator.with_mount(self.state, self.filesystem, finding).await?, file).await.map(|()| at)
    }
}

async fn save(tree: &Tree, file: &NamedTempFile) -> Result<(), DeploymentError> {
    let (mut archive, mut output) = (tree.archive().await?, File::from_std(file.reopen()?));
    copy(&mut archive, &mut output).await?;
    Ok(output.flush().await?)
}

// --- [SCHEDULE]

impl Operator<'_> {
    pub(crate) async fn archive_shared_files(&self) -> Result<(), DeploymentError> {
        let Some(schedule) = self.environment.backup.as_ref().and_then(|backup| backup.schedule) else { return Ok(()) };
        let run = &self.run.unlimited();
        let operator = &self.with_run(run);
        let (archives, state) = (Archives::open(operator)?, &operator.state().await?);
        let mut found = operator.sources(ArchiveFolder::Backups, &[] as &[Instance], volumes(self.environment), state, None).await.found;
        found.retain(|source| source.data.shared(state).is_some());
        if found.is_empty() {
            return Ok(());
        }
        let making = archives.with_archiver(ArchiveFolder::Backups, Expiry::Scheduled, async |archiver| {
            let making = stream::iter(found.chunks(1)).map(async |source| {
                let is_due = archiver.is_due(run, source, state, schedule.every).await?;
                if is_due { DeploymentError::all(operator.make(archiver, source, state).await.failures) } else { Ok(()) }
            });
            DeploymentError::collected(making.buffered(run.parallel.get()).collect::<Vec<_>>().await)
        });
        making.await
    }
}
