use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use jiff::Timestamp;
use nonempty_collections::{NEVec, NonEmptyIterator, nev};
use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, Platform};
use secrecy::{ExposeSecret, SecretString};
use tokio::sync::OnceCell;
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
use zirbana_state::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationTarget};
use zirbana_state::unit::Revision;

use crate::DeploymentError;
use crate::accounts::credentials::app_variable;
use crate::application::image::{self, BuildInput, Runnable};
use crate::application::{LaunchFailure, plain};
use crate::host::Host;

// --- [RELEASE] --------------------------------------------------------------------------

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
        state: &mut Snapshot,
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
        let revision = state.releases().find(|previous| previous.fingerprint == fingerprint).map_or_else(|| Revision::new(host.started), |previous| previous.revision);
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
        claim: &mut Claim<'_>,
    ) -> Result<Vec<(Name, DeploymentError)>, DeploymentError> {
        let mut failures = Vec::new();
        for app in &self.document.apps {
            let settings = plain(app, Some(self.environment));
            let destinations = runs.iter().filter(|run| run.process.app == app.id).flat_map(|run| run.on.iter().map(|(machine, _)| machine)).collect::<BTreeSet<_>>();
            let mut platforms: Vec<(&Platform, NEVec<(&Id<{ Kind::Machine }>, &Docker, &Daemon)>)> = Vec::new();
            for machine in destinations {
                let Some((_, docker, daemon)) = engines.get(machine.name()) else { continue };
                let machine = (machine, docker, daemon);
                match platforms.iter_mut().find(|(platform, _)| **platform == daemon.platform) {
                    Some((_, machines)) => machines.push(machine),
                    None => platforms.push((&daemon.platform, NEVec::new(machine))),
                }
            }
            for (platform, targets) in platforms {
                let build = self.operation(OperationTarget::Artifact { app: app.id.clone(), platform: platform.clone() }, OperationAction::Build);
                let recorded_digest = artifact(claim.state(), &build);
                let replicas = targets
                    .iter()
                    .map(|&(machine, docker, daemon)| {
                        let target = OperationTarget::ArtifactReplica { app: app.id.clone(), platform: platform.clone(), at: machine.name().clone() };
                        let operation = self.operation(target, OperationAction::Adopt);
                        let saved = artifact(claim.state(), &operation);
                        (machine, docker, daemon, operation, saved)
                    })
                    .collect::<Vec<_>>();
                let (_, builder, platform_host) = *targets.first();
                claim.intend(&build, Timestamp::now(), None).await?;
                let assembled = async {
                    let evidence = replicas.iter().filter_map(|(_, docker, _, _, native)| native.as_ref().or(recorded_digest.as_ref()).map(|digest| (*docker, digest)));
                    match resident(platform, evidence).await? {
                        Some(artifact) => Ok(artifact),
                        None => {
                            let image = image::image((builder, platform_host), host, &self.document.backend, app, self.input.as_ref(), &settings, (Some(images), bound)).await?;
                            match recorded_digest.as_ref() {
                                Some(digest) if digest != &image.reference.digest => Err(DockerError::ImageChanged { image: app.id.to_string(), digest: digest.clone() }.into()),
                                _ => Ok((builder, image)),
                            }
                        }
                    }
                }
                .await;
                let (source, image) = match assembled {
                    Ok(artifact) => artifact,
                    Err(error) => {
                        failures.push((targets.first().0.name().clone(), app_failure(app, error)));
                        continue;
                    }
                };
                let digest = &image.reference.digest;
                claim.complete(&build, NativeReceipt::Artifact { digest: recorded_digest.unwrap_or_else(|| digest.clone()) }, Timestamp::now()).await?;
                for (machine, _, _, operation, _) in &replicas {
                    claim.intend(operation, Timestamp::now(), Some((*machine).clone())).await?;
                }
                let (layout, platforms) = (OnceCell::new(), nev![platform.clone()]);
                let replicated = stream::iter(replicas)
                    .map(async |(machine, destination, daemon, operation, saved)| {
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
                                    let layout = layout.get_or_try_init(|| source.export_image(digest, &platforms, None)).await?;
                                    destination.import_image(layout, daemon).await?.into()
                                }
                            };
                            match saved {
                                Some(expected) if runnable.reference.digest != expected => Err(DockerError::ImageChanged { image: app.id.to_string(), digest: expected }),
                                _ => Ok(runnable),
                            }?
                        };
                        (machine, operation, resident)
                    })
                    .buffer_unordered(bound.get());
                let mut replicated = std::pin::pin!(replicated);
                let mut rejected = Vec::new();
                while let Some((machine, operation, resident)) = replicated.next().await {
                    match resident {
                        Ok(runnable) => {
                            claim.complete(&operation, NativeReceipt::Artifact { digest: runnable.reference.digest.clone() }, Timestamp::now()).await?;
                            self.runnable.entry(machine.name().clone()).or_default().insert(app.id.clone(), runnable);
                        }
                        Err(error) => rejected.push((machine.name().clone(), app_failure(app, error.into()))),
                    }
                }
                rejected.sort_unstable_by(|(left, _), (right, _)| left.cmp(right));
                failures.extend(rejected);
            }
        }
        Ok(failures)
    }
}

pub(crate) async fn capture(document: &Document, host: &Host, runs: &[Run]) -> Result<Option<BuildInput>, DeploymentError> {
    let built = assigned(document, runs).filter(|app| !matches!(app.source, Source::Image(_))).collect::<Vec<_>>();
    if built.is_empty() { Ok(None) } else { image::input(host, &built).await.map(Some) }
}

fn reusable_seed(state: &Snapshot, runs: &[Run], resumed: bool, (id, entry): (&OperationId, &Operation), (app, process): (&Id<{ Kind::App }>, &Name)) -> bool {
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

fn artifact(state: &Snapshot, id: &OperationId) -> Option<Digest> {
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
