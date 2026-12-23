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
use zirbana_state::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget, Revision};

use crate::accounts::credentials::app_variable;
use crate::application::LaunchFailure;
use crate::application::configuration::plain;
use crate::application::image::{self, BuildInput, Runnable};
use crate::host::Host;
use crate::record::Deployed;
use crate::{DeploymentError, configuration};

// --- [RELEASE] -------------------------------------------------------------------------

pub(crate) struct Release<'definition> {
    document: &'definition Document,
    environment: &'definition Environment,
    input: Option<BuildInput>,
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
        input: Option<BuildInput>,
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
        let abandoned = state.pending().filter(|pending| state.journal().for_revision(pending.revision).any(|(_, held)| matches!(held.outcome(), Some(OperationOutcome::Rejected { .. }))));
        let removed_since =
            |previous: &DeploymentIdentity| state.journal().iter().any(|(id, held)| id.action == OperationAction::Retire && id.revision.at > previous.revision.at && held.outcome().is_some());
        let held = state.releases().find(|previous| previous.fingerprint == fingerprint && Some(*previous) != abandoned && !removed_since(previous));
        let revision = held.map_or_else(|| Revision::new(host.started), |previous| previous.revision);
        let resumed = state.pending().or_else(|| state.applied()).is_some_and(|current| current.revision == revision);
        let ambiguous = state.journal().unsettled().filter(|(id, _)| id.revision != revision).find(|(id, entry)| match (&id.target, id.action, entry.receipts().first()) {
            (OperationTarget::Seed { app, process, .. }, OperationAction::Run, Some(NativeReceipt::Task { .. })) => !reusable_seed(state, runs, resumed, (id, entry), (app, process)),
            (OperationTarget::Task { .. }, OperationAction::Run, Some(NativeReceipt::Task { .. })) | (OperationTarget::Ingress(_), OperationAction::Publish, Some(NativeReceipt::Route { .. })) => true,
            _ => false,
        });
        if let Some((id, entry)) = ambiguous {
            return Err(DeploymentError::Unsupported {
                target: environment.id.name().clone(),
                reason: format!("{} for release {} still needs its native outcome recovered for request {}", id.target, id.revision, entry.request()),
            });
        }
        Ok(Self { document, environment, input, identity: DeploymentIdentity { revision, fingerprint }, runnable: BTreeMap::new() })
    }

    pub(crate) const fn operation(&self, target: OperationTarget, action: OperationAction) -> OperationId { OperationId { revision: self.identity.revision, target, action } }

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
                    let saved = artifact(claim.state(), &operation);
                    (machine, docker, daemon, operation, saved)
                })
                .collect::<Vec<_>>();
            let recorded_digest = artifact(claim.state(), &build);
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
                    let image = Box::pin(image::image((builder, platform_host), host, &self.document.backend, app, self.input.as_ref(), &settings, (Some(images), bound))).await?;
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

fn artifact(state: &Snapshot<Deployed>, id: &OperationId) -> Option<Digest> {
    match state.journal().get(id)?.receipts().last()? {
        NativeReceipt::Artifact { digest } => Some(digest.clone()),
        _ => None,
    }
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
