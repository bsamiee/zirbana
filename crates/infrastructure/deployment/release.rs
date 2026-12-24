use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;

use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use jiff::Timestamp;
use nonempty_collections::{NEVec, NonEmptyIterator, nev};
use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, Platform};
use secrecy::{ExposeSecret, SecretString};
use tokio::sync::{Mutex, OnceCell, Semaphore};
use zirbana::app::process::Once;
use zirbana::app::source::Source;
use zirbana::app::{App, Setting};
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Id, Kind};
use zirbana_docker::{Daemon, Docker, DockerError};
use zirbana_placement::resources::Run;
use zirbana_registry::PinnedImage;
use zirbana_state::environment::{Claim, DeploymentIdentity, Snapshot};
use zirbana_state::errors::StateFailure;
use zirbana_state::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget, ReleaseSource, Revision};

use crate::accounts::credentials::app_variable;
use crate::application::LaunchFailure;
use crate::application::configuration::plain;
use crate::application::container::process_name;
use crate::application::image::{self, BuildInput, Runnable};
use crate::host::Host;
use crate::inventory::Inventory;
use crate::record::Deployed;
use crate::{DeploymentError, configuration};

// --- [RELEASE] -------------------------------------------------------------------------

pub(crate) struct Release<'definition> {
    document: &'definition Document,
    environment: &'definition Environment,
    input: Option<BuildInput>,
    predecessors: Vec<Revision>,
    pub(crate) identity: DeploymentIdentity,
    pub(crate) runnable: BTreeMap<Name, BTreeMap<Id<{ Kind::App }>, Runnable>>,
}

impl<'definition> Release<'definition> {
    pub(crate) fn new(
        (document, environment): (&'definition Document, &'definition Environment),
        host: &Host,
        runs: &[Run],
        declared: &impl serde::Serialize,
        names: &BTreeMap<String, SecretString>,
        state: &mut Snapshot<Deployed>,
        (input, inventory): (Option<BuildInput>, &Inventory),
    ) -> Result<Self, DeploymentError> {
        let secrets = assigned(document, runs)
            .flat_map(|app| {
                app.settings.iter().filter_map(|(key, setting)| match setting {
                    Setting::Secret => {
                        let key = app_variable(&app.id, key);
                        let value = names.get(key.as_ref()).map(ExposeSecret::expose_secret);
                        Some((key, value))
                    }
                    Setting::Plain(_) => None,
                })
            })
            .collect::<BTreeMap<_, _>>();
        let fingerprint = state.release_fingerprint(&(declared, input.as_ref().map(BuildInput::identity)), &secrets)?;
        let journal = state.journal();
        let retired = journal.latest_where(&OperationTarget::Release, |id, entry| id.action == OperationAction::Retire && entry.outcome() == Some(&OperationOutcome::Applied));
        let held = state.releases().next().filter(|previous| previous.fingerprint == fingerprint).and_then(|previous| {
            let (id, entry) =
                journal.for_revision(previous.revision).find(|(id, _)| id.target == OperationTarget::Release && matches!(id.action, OperationAction::Apply | OperationAction::Rollback))?;
            let valid = !matches!(entry.outcome(), Some(OperationOutcome::Rejected { .. })) && retired.is_none_or(|(_, retired)| retired.sequence() < entry.sequence());
            valid.then_some((previous, id.action))
        });
        let reused = match held {
            Some((held, OperationAction::Apply)) => {
                let project = crate::ownership::project(&document.backend, environment.id.name());
                let changed = recreated(state, inventory, &project, held.revision)?;
                let rejected = journal.for_revision(held.revision).any(|(_, entry)| matches!(entry.outcome(), Some(OperationOutcome::Rejected { .. })));
                (!changed && !rejected).then_some(held.revision)
            }
            _ => None,
        };
        let revision = reused.unwrap_or_else(|| Revision::new(host.started));
        let source = reused.map_or_else(|| held.map(|(held, _)| held.revision), |prior| ancestry(state, prior));
        let predecessors = source.into_iter().flat_map(|source| lineage(state, source)).take_while(|&source| source != revision).collect::<Vec<_>>();
        let pending_publication = state.pending().filter(|pending| held.is_none_or(|(held, _)| held != *pending)).and_then(|pending| {
            journal
                .for_revision(pending.revision)
                .find(|(id, entry)| matches!(id.target, OperationTarget::Ingress(_)) && id.action == OperationAction::Publish && entry.outcome() == Some(&OperationOutcome::Applied))
        });
        let ambiguous = state.journal().unsettled().filter(|(id, _)| id.revision != revision).find(|(id, entry)| match (&id.target, id.action, entry.receipts().first()) {
            (OperationTarget::Seed { app, process, .. }, OperationAction::Run, Some(NativeReceipt::Task { .. })) => !reusable_seed(state, runs, held.is_some(), (id, entry), (app, process)),
            (OperationTarget::Task { .. }, OperationAction::Run, _) | (OperationTarget::Route(_) | OperationTarget::Ingress(_), OperationAction::Publish, _) => !predecessors.contains(&id.revision),
            (OperationTarget::Route(_), OperationAction::Retire, _) => true,
            _ => false,
        });
        if let Some((id, entry)) = pending_publication.or(ambiguous) {
            return Err(DeploymentError::Unsupported {
                target: environment.id.name().clone(),
                reason: format!("{} for release {} still needs its native outcome recovered for request {}", id.target, id.revision, entry.request()),
            });
        }
        Ok(Self { document, environment, input, predecessors, identity: DeploymentIdentity { revision, fingerprint }, runnable: BTreeMap::new() })
    }

    pub(crate) const fn operation(&self, target: OperationTarget, action: OperationAction) -> OperationId { OperationId { revision: self.identity.revision, target, action } }

    pub(crate) fn begin(&self, state: &mut Snapshot<Deployed>, source: Option<ReleaseSource>, at: Timestamp) -> Result<OperationId, StateFailure> {
        let obsolete = state
            .journal()
            .unsettled()
            .filter(|(id, _)| matches!((&id.target, id.action), (OperationTarget::Ingress(_), OperationAction::Publish)) && self.predecessors.contains(&id.revision))
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>();
        for id in obsolete {
            let reason = format!("release {} replaces its native ingress", self.identity.revision);
            state.journal_mut().finish(&id, OperationOutcome::Rejected { reason }, at)?;
        }
        let receipt = self.predecessors.first().map_or_else(|| source.map(NativeReceipt::ReleaseSource), |&source| Some(NativeReceipt::ReleaseRepair { source }));
        state.begin_release(self.identity.clone(), OperationAction::Apply, receipt, at)
    }

    pub(crate) fn task(&self, state: &Snapshot<Deployed>, target: OperationTarget) -> OperationId {
        let id = self.operation(target, OperationAction::Run);
        self.prior(state, &id, |held| !matches!(held.outcome(), Some(OperationOutcome::Rejected { .. })) || !held.receipts().is_empty()).map_or(id, |(prior, _)| prior.clone())
    }

    fn prior<'state>(&self, state: &'state Snapshot<Deployed>, operation: &OperationId, evidence: impl Fn(&Operation) -> bool) -> Option<(&'state OperationId, &'state Operation)> {
        core::iter::once(operation.revision)
            .chain(self.predecessors.iter().copied())
            .find_map(|revision| state.journal().for_revision(revision).find(|(id, held)| id.target == operation.target && id.action == operation.action && evidence(held)))
    }

    pub(crate) async fn acquire(
        &mut self,
        host: &Host,
        runs: &[Run],
        engines: &BTreeMap<Name, (zirbana_ssh::Client, Docker, Daemon)>,
        images: &HashMap<Reference, PinnedImage>,
        bound: NonZero<usize>,
        claim: &mut Claim<'_, Deployed>,
    ) -> Result<Vec<(Name, DeploymentError)>, DeploymentError> {
        let artifacts = self.document.apps.iter().flat_map(|app| {
            let destinations = runs.iter().filter(|run| run.process.app == app.id).flat_map(|run| run.on.iter().map(|(machine, _)| machine)).collect::<BTreeSet<_>>();
            let mut platforms: Vec<(&App, &Platform, NEVec<(&Id<{ Kind::Machine }>, &Docker, &Daemon)>)> = Vec::new();
            for machine in destinations {
                let Some((_, docker, daemon)) = engines.get(machine.name()) else { continue };
                let machine = (machine, docker, daemon);
                match platforms.iter_mut().find(|(_, platform, _)| **platform == daemon.platform) {
                    Some((_, _, machines)) => machines.push(machine),
                    None => platforms.push((app, &daemon.platform, NEVec::new(machine))),
                }
            }
            platforms
        });
        let (release, claim) = (&*self, Mutex::new(claim));
        let builders =
            engines.iter().map(|(name, (_, _, daemon))| (name, Semaphore::new(daemon.info.ncpu.and_then(|count| usize::try_from(count).ok()).unwrap_or(1).max(1)))).collect::<BTreeMap<_, _>>();
        let acquired = stream::iter(artifacts)
            .map(async |(app, platform, targets)| Box::pin(release.artifact(host, (app, platform), &targets, &builders, (images, bound), &claim)).await.map(|held| (app, held)))
            .buffered(bound.get())
            .try_collect::<Vec<_>>()
            .await?;
        let mut failures = Vec::new();
        for (app, machine, outcome) in acquired.into_iter().flat_map(|(app, held)| held.into_iter().map(move |(machine, outcome)| (app, machine, outcome))) {
            match outcome {
                Ok(runnable) => drop(self.runnable.entry(machine).or_default().insert(app.id.clone(), runnable)),
                Err(error) => failures.push((machine, app_failure(app, error))),
            }
        }
        Ok(failures)
    }

    async fn artifact(
        &self,
        host: &Host,
        (app, platform): (&App, &Platform),
        targets: &NEVec<(&Id<{ Kind::Machine }>, &Docker, &Daemon)>,
        builders: &BTreeMap<&Name, Semaphore>,
        (images, bound): (&HashMap<Reference, PinnedImage>, NonZero<usize>),
        claim: &Mutex<&mut Claim<'_, Deployed>>,
    ) -> Result<Vec<(Name, Result<Runnable, DeploymentError>)>, DeploymentError> {
        let build = self.operation(OperationTarget::Artifact { app: app.id.clone(), platform: platform.clone() }, OperationAction::Build);
        let (recorded_digest, replicas) = {
            let mut claim = claim.lock().await;
            let replicas = targets
                .iter()
                .map(|&(machine, docker, daemon)| {
                    let target = OperationTarget::ArtifactReplica { app: app.id.clone(), platform: platform.clone(), at: machine.name().clone() };
                    let operation = self.operation(target, OperationAction::Adopt);
                    let saved = self.artifact_digest(claim.state(), &operation);
                    (machine, docker, daemon, operation, saved)
                })
                .collect::<Vec<_>>();
            let recorded_digest = self.artifact_digest(claim.state(), &build);
            claim.intend(&build, Timestamp::now(), None).await?;
            (recorded_digest, replicas)
        };
        let (machine, builder, platform_host) = *targets.first();
        let assembled = Box::pin(async {
            let evidence = replicas.iter().filter_map(|(_, docker, _, _, native)| native.as_ref().or(recorded_digest.as_ref()).map(|digest| (*docker, digest)));
            match resident(platform, evidence).await? {
                Some(artifact) => Ok(artifact),
                None => {
                    let _building = OptionFuture::from(builders.get(machine.name()).map(Semaphore::acquire)).await.transpose().map_err(io::Error::other)?;
                    let settings = plain(app, Some(self.environment));
                    let project = crate::ownership::project(&self.document.backend, self.environment.id.name());
                    let image = Box::pin(image::image((builder, platform_host), host, (&self.document.backend, &project), app, self.input.as_ref(), &settings, (Some(images), bound))).await?;
                    match recorded_digest.as_ref() {
                        Some(digest) if digest != &image.reference.digest => Err(DockerError::ImageChanged { image: app.id.to_string(), digest: digest.clone() }.into()),
                        _ => Ok((builder, image)),
                    }
                }
            }
        })
        .await;
        let (source, image) = match assembled {
            Ok(artifact) => artifact,
            Err(error) => return Ok(vec![(targets.first().0.name().clone(), Err(error))]),
        };
        let digest = &image.reference.digest;
        {
            let mut claim = claim.lock().await;
            claim.complete(&build, NativeReceipt::Artifact { digest: recorded_digest.unwrap_or_else(|| digest.clone()) }, Timestamp::now()).await?;
            for (replica, _, _, operation, _) in &replicas {
                claim.intend(operation, Timestamp::now(), Some((*replica).clone())).await?;
            }
        }
        let (layout, platforms) = (OnceCell::new(), nev![platform.clone()]);
        stream::iter(replicas)
            .map(async |(replica, destination, daemon, operation, saved)| {
                let resident: Result<_, DockerError> = try {
                    let known = OptionFuture::from(saved.as_ref().map(|expected| image::resident(destination, expected, platform))).await.transpose()?.flatten();
                    let runnable = match (known, &app.source) {
                        (Some(held), _) => held,
                        (None, _) if core::ptr::eq(source, destination) => image.clone(),
                        (None, Source::Image(declared)) => {
                            let reference = declared.reference();
                            let pinned = images.get(reference).ok_or_else(|| DockerError::Missing { subject: reference.to_string() })?;
                            destination.acquire(pinned, Some(platform)).await?.into()
                        }
                        (None, _) => {
                            let layout = layout.get_or_try_init(|| source.export_image(digest, &platforms)).await?;
                            destination.import_image(layout, daemon).await?.into()
                        }
                    };
                    match saved {
                        Some(expected) if runnable.reference.digest != expected => Err(DockerError::ImageChanged { image: app.id.to_string(), digest: expected }),
                        _ => Ok(runnable),
                    }?
                };
                if let Ok(runnable) = &resident {
                    claim.lock().await.complete(&operation, NativeReceipt::Artifact { digest: runnable.reference.digest.clone() }, Timestamp::now()).await?;
                }
                Ok((replica.name().clone(), resident.map_err(DeploymentError::from)))
            })
            .buffered(bound.get())
            .try_collect()
            .await
    }

    fn artifact_digest(&self, state: &Snapshot<Deployed>, operation: &OperationId) -> Option<Digest> {
        let (_, held) = self.prior(state, operation, |held| matches!(held.receipts().last(), Some(NativeReceipt::Artifact { .. })))?;
        match held.receipts().last()? {
            NativeReceipt::Artifact { digest } => Some(digest.clone()),
            _ => None,
        }
    }
}

pub(crate) async fn capture(document: &Document, host: &Host, runs: &[Run]) -> Result<Option<BuildInput>, DeploymentError> {
    let built = assigned(document, runs).filter(|app| !matches!(app.source, Source::Image(_))).collect::<Vec<_>>();
    if built.is_empty() { Ok(None) } else { image::input(host, configuration::locate(built, host)).await.map(Some) }
}

fn reusable_seed(state: &Snapshot<Deployed>, runs: &[Run], resumed: bool, (id, entry): (&OperationId, &Operation), (app, process): (&Id<{ Kind::App }>, &Name)) -> bool {
    resumed
        && runs
            .iter()
            .any(|run| run.process.app == *app && run.process.process == *process && matches!(run.once, Once::Seed { .. }) && entry.machine().is_some_and(|machine| run.on.keys().next().0 == machine))
        && state.journal().latest_where(&id.target, |other, _| other.action == OperationAction::Run).is_some_and(|(latest, _)| latest == id)
        && state.journal().for_revision(id.revision).try_fold(false, |seeded, (entry_id, _)| match entry_id.target {
            OperationTarget::DatabaseSeed { .. } => Some(true),
            OperationTarget::Release => None,
            _ => Some(seeded),
        }) == Some(true)
}

fn assigned<'document>(document: &'document Document, runs: &[Run]) -> impl Iterator<Item = &'document App> {
    let declared = runs.iter().map(|run| run.process.app.clone()).collect::<BTreeSet<_>>();
    document.apps.iter().filter(move |app| declared.contains(&app.id))
}

pub(crate) fn ancestry(state: &Snapshot<Deployed>, revision: Revision) -> Option<Revision> {
    let journal = state.journal();
    journal.repair_source(revision).or_else(|| {
        journal.for_revision(revision).find(|(id, _)| id.target == OperationTarget::Release && id.action == OperationAction::Rollback)?.1.receipts().iter().find_map(|receipt| match receipt {
            NativeReceipt::Rollback { to, .. } => Some(*to),
            _ => None,
        })
    })
}

pub(crate) fn lineage(state: &Snapshot<Deployed>, revision: Revision) -> impl Iterator<Item = Revision> + '_ {
    let mut seen = BTreeSet::new();
    core::iter::successors(Some(revision), |&source| ancestry(state, source)).take_while(move |&source| seen.insert(source))
}

fn recreated(state: &Snapshot<Deployed>, inventory: &Inventory, project: &zirbana_docker::Project, revision: Revision) -> Result<bool, DeploymentError> {
    let host = |name: &Name| inventory.machines.get(name).and_then(|machine| machine.host.as_ref());
    for (id, entry) in state.journal().for_revision(revision) {
        let changed = match (&id.target, id.action, entry.receipts().last()) {
            (OperationTarget::Process { machine, app, process, replica }, OperationAction::Apply, Some(NativeReceipt::Process { id: native, .. })) => host(machine.name())
                .and_then(|host| host.containers.as_ref())
                .is_some_and(|containers| containers.get(&process_name(project, app.name(), process, *replica)).map(|held| &held.id) != Some(native)),
            (OperationTarget::Machine(machine), OperationAction::Apply, Some(NativeReceipt::Machine { identity })) =>
                host(machine.name()).is_some_and(|host| matches!(&host.docker, crate::inventory::ssh::Docker::Available { id: Some(native), .. } if native != identity)),
            (OperationTarget::Ingress(machine), OperationAction::Publish, _) => crate::ingress::recreated(entry, project, machine.name(), inventory)?,
            (OperationTarget::ManagedDatabase(name), action, _) if entry.outcome() == Some(&OperationOutcome::Applied) =>
                inventory.managed.get(name).is_some_and(|change| change.requires_revision(action)),
            _ => false,
        };
        if changed {
            return Ok(true);
        }
    }
    Ok(false)
}

async fn resident<'docker, 'digest>(platform: &Platform, sources: impl IntoIterator<Item = (&'docker Docker, &'digest Digest)>) -> Result<Option<(&'docker Docker, Runnable)>, DockerError> {
    let mut unobserved = None;
    for (docker, digest) in sources {
        match image::resident(docker, digest, platform).await {
            Ok(Some(image)) => return Ok(Some((docker, image))),
            Ok(None) => (),
            Err(error) => {
                unobserved.get_or_insert(error);
            }
        }
    }
    unobserved.map_or(Ok(None), Err)
}

pub(crate) fn app_failure(app: &App, source: DeploymentError) -> DeploymentError { DeploymentError::Applications(NEVec::new(LaunchFailure { app: app.id.name().clone(), source: Box::new(source) })) }
