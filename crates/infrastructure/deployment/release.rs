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
use tokio::sync::{OnceCell, Semaphore};
use zirbana::app::process::Trigger;
use zirbana::app::source::Source;
use zirbana::app::{App, Setting};
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_docker::{Daemon, Docker, DockerError};
use zirbana_placement::resources::Run;
use zirbana_provisioning::graph::Action;
use zirbana_registry::PinnedImage;
use zirbana_state::StateFailure;
use zirbana_state::records::Revision;

use crate::DeploymentError;
use crate::accounts::credentials::app_variable;
use crate::application::container::process_name;
use crate::application::image::{self, BuildInput, Runnable};
use crate::host::Host;
use crate::inventory::Inventory;
use crate::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget, ReleaseSource};
use crate::state::{Claim, DeploymentIdentity, Snapshot};

// --- [RELEASE] -------------------------------------------------------------------------

pub(crate) struct Release<'definition> {
    document: &'definition Document,
    environment: &'definition Environment,
    input: Option<BuildInput>,
    predecessors: Vec<Revision>,
    pub unsettled: Vec<(Address, String)>,
    pub(crate) identity: DeploymentIdentity,
}

impl<'definition> Release<'definition> {
    pub(crate) fn new(
        (document, environment): (&'definition Document, &'definition Environment),
        host: &Host,
        runs: &[Run],
        declared: &impl serde::Serialize,
        names: &BTreeMap<String, SecretString>,
        state: &mut Snapshot,
        (input, inventory): (Option<BuildInput>, &Inventory),
    ) -> Result<Self, DeploymentError> {
        let secrets = assigned(document, runs)
            .flat_map(|app| {
                app.settings.iter().filter_map(|(key, setting)| match setting {
                    Setting::Secret {} => {
                        let key = app_variable(&app.id, key);
                        let value = names.get(key.as_ref()).map(ExposeSecret::expose_secret);
                        Some((key, value))
                    }
                    Setting::Plain(_) => None,
                })
            })
            .collect::<BTreeMap<_, _>>();
        let fingerprint = state.fingerprint(&(declared, input.as_ref().map(BuildInput::identity), &secrets))?;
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
                let rejected = journal.for_revision(held.revision).any(|(id, _)| matches!(journal.get(id).and_then(Operation::outcome), Some(OperationOutcome::Rejected { .. })));
                (!changed && !rejected).then_some(held.revision)
            }
            _ => None,
        };
        let revision = reused.unwrap_or_else(|| Revision::new(host.started));
        let source = reused.map_or_else(|| held.map(|(held, _)| held.revision), |prior| ancestry(state, prior));
        let predecessors = source.into_iter().flat_map(|source| lineage(state, source)).take_while(|&source| source != revision).collect::<Vec<_>>();
        let unsettled = journal.unsettled().filter(|(id, _)| id.revision != revision).filter_map(|(id, entry)| {
            let subject = match (&id.target, id.action) {
                (OperationTarget::Seed { app, process, .. }, OperationAction::Run) => {
                    let is_unknown = matches!(entry.receipts().first(), Some(NativeReceipt::Task { .. })) && !reusable_seed(state, runs, held.is_some(), (id, entry), (app, process));
                    is_unknown.then(|| Address::from(app).child(Segment::Process(process.clone())))
                }
                (OperationTarget::Route(domain), OperationAction::Retire) => Some(Segment::Route(domain.clone()).into()),
                _ => None,
            };
            Some((subject?, format!("{} for release {} still needs its native outcome recovered for request {}", id.target, id.revision, entry.request())))
        });
        let unsettled = unsettled.collect();
        Ok(Self { document, environment, input, predecessors, unsettled, identity: DeploymentIdentity { revision, fingerprint } })
    }

    pub(crate) const fn operation(&self, target: OperationTarget, action: OperationAction) -> OperationId { OperationId { revision: self.identity.revision, target, action } }

    pub(crate) fn begin(&self, state: &mut Snapshot, source: Option<ReleaseSource>, at: Timestamp) -> Result<OperationId, StateFailure> {
        let receipt = self.predecessors.first().map_or_else(|| source.map(NativeReceipt::ReleaseSource), |&source| Some(NativeReceipt::ReleaseRepair { source }));
        state.begin_release(self.identity.clone(), OperationAction::Apply, receipt, at)
    }

    pub(crate) fn task(&self, state: &Snapshot, target: OperationTarget) -> OperationId {
        let id = self.operation(target, OperationAction::Run);
        self.prior(state, &id, |held| !matches!(held.outcome(), Some(OperationOutcome::Rejected { .. })) || !held.receipts().is_empty()).map_or(id, |(prior, _)| prior.clone())
    }

    fn prior<'state>(&self, state: &'state Snapshot, operation: &OperationId, evidence: impl Fn(&Operation) -> bool) -> Option<(&'state OperationId, &'state Operation)> {
        core::iter::once(operation.revision)
            .chain(self.predecessors.iter().copied())
            .find_map(|revision| state.journal().for_revision(revision).find(|(id, held)| id.target == operation.target && id.action == operation.action && evidence(held)))
    }

    pub(crate) async fn artifact(
        &self,
        host: &Host,
        app: &App,
        targets: &NEVec<(&Id<{ Kind::Machine }>, &Docker, &Daemon)>,
        builds: &Semaphore,
        (images, bound): (&HashMap<Reference, PinnedImage>, NonZero<usize>),
        claim: &Claim,
    ) -> Result<Vec<(Name, Runnable)>, DeploymentError> {
        let platform = &targets.first().2.platform;
        let build = self.operation(OperationTarget::Artifact { app: app.id.clone(), platform: platform.clone() }, OperationAction::Build);
        let (recorded_digest, replicas) = {
            let state = claim.state();
            let replicas = targets
                .iter()
                .map(|&(machine, docker, _)| {
                    let target = OperationTarget::ArtifactReplica { app: app.id.clone(), platform: platform.clone(), at: machine.name().clone() };
                    let operation = self.operation(target, OperationAction::Adopt);
                    let saved = self.artifact_digest(&state, &operation);
                    (machine, docker, operation, saved)
                })
                .collect::<Vec<_>>();
            let recorded_digest = self.artifact_digest(&state, &build);
            claim.intend(&build, Timestamp::now(), None).await?;
            (recorded_digest, replicas)
        };
        let (_, builder, platform_host) = *targets.first();
        let (source, image) = Box::pin(async {
            let evidence = replicas.iter().filter_map(|(_, docker, _, native)| native.as_ref().or(recorded_digest.as_ref()).map(|digest| (*docker, digest)));
            match resident(platform, evidence).await? {
                Some(artifact) => Ok(artifact),
                None => {
                    let _building = builds.acquire().await.map_err(io::Error::other)?;
                    let project = crate::ownership::project(&self.document.backend, self.environment.id.name());
                    let image = Box::pin(image::image((builder, platform_host), host, (&self.document.backend, &project), app, self.input.as_ref(), (Some(images), bound))).await?;
                    match recorded_digest.as_ref() {
                        Some(digest) if digest != &image.reference.digest => Err(DeploymentError::from(DockerError::ImageChanged { image: app.id.to_string(), digest: digest.clone() })),
                        _ => Ok((builder, image)),
                    }
                }
            }
        })
        .await?;
        let digest = &image.reference.digest;
        {
            claim.complete(&build, NativeReceipt::Artifact { digest: recorded_digest.unwrap_or_else(|| digest.clone()) }, Timestamp::now()).await?;
            for (replica, _, operation, _) in &replicas {
                claim.intend(operation, Timestamp::now(), Some((*replica).clone())).await?;
            }
        }
        let (layout, platforms) = (OnceCell::new(), nev![platform.clone()]);
        stream::iter(replicas)
            .map(async |(replica, destination, operation, saved)| {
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
                            destination.import_image(layout, platform).await?.into()
                        }
                    };
                    match saved {
                        Some(expected) if runnable.reference.digest != expected => Err(DockerError::ImageChanged { image: app.id.to_string(), digest: expected }),
                        _ => Ok(runnable),
                    }?
                };
                let runnable = resident?;
                claim.complete(&operation, NativeReceipt::Artifact { digest: runnable.reference.digest.clone() }, Timestamp::now()).await?;
                Ok((replica.name().clone(), runnable))
            })
            .buffered(bound.get())
            .try_collect()
            .await
    }

    fn artifact_digest(&self, state: &Snapshot, operation: &OperationId) -> Option<Digest> {
        let (_, held) = self.prior(state, operation, |held| matches!(held.receipts().last(), Some(NativeReceipt::Artifact { .. })))?;
        match held.receipts().last()? {
            NativeReceipt::Artifact { digest } => Some(digest.clone()),
            _ => None,
        }
    }
}

pub(crate) async fn capture(document: &Document, host: &Host, runs: &[Run], bound: NonZero<usize>) -> Result<Option<BuildInput>, DeploymentError> {
    let built = assigned(document, runs).filter(|app| !matches!(app.source, Source::Image(_))).collect::<Vec<_>>();
    if built.is_empty() { Ok(None) } else { image::capture(host, built, bound).await.map(Some) }
}

fn reusable_seed(state: &Snapshot, runs: &[Run], resumed: bool, (id, entry): (&OperationId, &Operation), (app, process): (&Id<{ Kind::App }>, &Name)) -> bool {
    resumed
        && runs.iter().any(|run| {
            run.process.app == *app && run.process.process == *process && matches!(run.trigger, Trigger::Seed(_)) && entry.machine().is_some_and(|machine| run.on.keys().next().0 == machine)
        })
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

pub(crate) fn ancestry(state: &Snapshot, revision: Revision) -> Option<Revision> {
    let journal = state.journal();
    journal.repair_source(revision).or_else(|| {
        journal.for_revision(revision).find(|(id, _)| id.target == OperationTarget::Release && id.action == OperationAction::Rollback)?.1.receipts().iter().find_map(|receipt| match receipt {
            NativeReceipt::Rollback { to, .. } => Some(*to),
            _ => None,
        })
    })
}

pub(crate) fn lineage(state: &Snapshot, revision: Revision) -> impl Iterator<Item = Revision> + '_ {
    let mut seen = BTreeSet::new();
    core::iter::successors(Some(revision), |&source| ancestry(state, source)).take_while(move |&source| seen.insert(source))
}

fn recreated(state: &Snapshot, inventory: &Inventory, project: &zirbana_docker::Project, revision: Revision) -> Result<bool, DeploymentError> {
    let host = |name: &Name| inventory.machines.get(name).and_then(|machine| machine.host.as_ref());
    for (id, entry) in state.journal().for_revision(revision) {
        let changed = match (&id.target, id.action, entry.receipts().last()) {
            (OperationTarget::Process { machine, app, process, replica }, OperationAction::Apply, Some(NativeReceipt::Process { id: native, .. })) => host(machine.name())
                .and_then(|host| host.containers())
                .is_some_and(|containers| containers.get(&process_name(project, app.name(), process, *replica)).map(|held| &held.id) != Some(native)),
            (OperationTarget::Machine(machine), OperationAction::Apply, Some(NativeReceipt::Machine { identity })) =>
                host(machine.name()).and_then(|host| host.engine()).is_some_and(|native| native != identity),
            (OperationTarget::Ingress { machine, .. }, OperationAction::Publish, _) => crate::ingress::recreated(entry, project, machine.name(), inventory)?,
            _ => false,
        };
        if changed {
            return Ok(true);
        }
    }
    let is_resumed = |name: &Name| state.record(&crate::hosted::server_of(name)).is_some_and(|record| record.open().is_some());
    Ok(inventory.managed.iter().any(|(name, change)| change.action != Action::Keep && !is_resumed(name)))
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
