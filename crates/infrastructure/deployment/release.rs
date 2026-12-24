use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use futures::future::join_all;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::{NEVec, NonEmptyIterator};
use oci_spec::distribution::Reference;
use secrecy::{ExposeSecret, SecretString};
use zirbana::app::process::Trigger;
use zirbana::app::source::Source;
use zirbana::app::{App, Setting};
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_docker::DockerError;
use zirbana_placement::resources::Run;
use zirbana_provisioning::graph::Action;
use zirbana_registry::{PinnedImage, platforms};
use zirbana_state::StateFailure;
use zirbana_state::records::Revision;

use crate::DeploymentError;
use crate::accounts::credentials::app_variable;
use crate::application::container::process_name;
use crate::application::image::{Builds, Engine, Runnable};
use crate::host::Host;
use crate::inventory::Inventory;
use crate::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget, ReleaseSource};
use crate::state::{Claim, DeploymentIdentity, Snapshot};

// --- [RELEASE] -------------------------------------------------------------------------

pub(crate) struct Release<'definition> {
    builds: Builds<'definition>,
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
        (builds, inventory): (Builds<'definition>, &Inventory),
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
        let fingerprints = builds.identities()?.nonempty_iter().map(|built| state.fingerprint(&(declared, built, &secrets))).collect::<Result<NEVec<_>, _>>()?;
        let journal = state.journal();
        let retired = journal.latest_where(&OperationTarget::Release, |id, entry| id.action == OperationAction::Retire && entry.outcome() == Some(&OperationOutcome::Applied));
        let held = state.releases().next().filter(|previous| fingerprints.contains(&previous.fingerprint)).and_then(|previous| {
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
                let displaced = journal.for_revision(held.revision).any(|(id, entry)| match (&id.target, entry.receipts().last()) {
                    (OperationTarget::Artifact { app, .. }, Some(NativeReceipt::Artifact { digest })) => !builds.still_holds(app.name(), digest),
                    _ => false,
                });
                (!changed && !rejected && !displaced).then_some(held.revision)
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
        let fingerprint = reused.and(held).map_or(*fingerprints.first(), |(held, _)| held.fingerprint);
        Ok(Self { builds, predecessors, unsettled, identity: DeploymentIdentity { revision, fingerprint } })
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
        app: &App,
        engines: &NEVec<Engine<'_>>,
        (images, bound): (&HashMap<Reference, PinnedImage>, NonZero<usize>),
        claim: &Claim,
    ) -> Result<BTreeMap<Name, Runnable>, DeploymentError> {
        let operations = |engine: &Engine<'_>| {
            let (app, platform) = (app.id.clone(), engine.platform.clone());
            let replica = OperationTarget::ArtifactReplica { app: app.clone(), platform: platform.clone(), at: engine.machine.name().clone() };
            [self.operation(OperationTarget::Artifact { app, platform }, OperationAction::Build), self.operation(replica, OperationAction::Adopt)]
        };
        let intending = claim.update(|draft| {
            engines.iter().try_for_each(|engine| {
                let [build, replica] = operations(engine);
                draft.journal_mut().intend(&build, Timestamp::now(), None)?;
                draft.journal_mut().intend(&replica, Timestamp::now(), Some(engine.machine.clone())).map(drop)
            })
        });
        intending.await.map_err(|error: StateFailure| error)?;
        let declared = match &app.source {
            Source::Image(source) => Some(images.get(source.reference()).ok_or_else(|| DockerError::Missing { subject: source.reference().to_string() })?),
            Source::Base(_) | Source::Files(_) => None,
        };
        let is_shared = declared.is_some() || self.builds.repository.is_some();
        let groups = engines.iter().into_group_map_by(|engine| (!is_shared).then(|| platforms::display(engine.platform).to_string()));
        let acquired = join_all(groups.into_values().filter_map(|group| NEVec::try_from_vec(group.into_iter().copied().collect())).map(async |group| {
            let image = match declared {
                Some(image) => image.clone(),
                None => Box::pin(self.builds.image(app, &group)).await?,
            };
            let acquiring = stream::iter(&group).map(async |engine| {
                let runnable = Runnable::from(engine.docker.acquire(&image, Some(engine.platform)).await?);
                let digest = &runnable.reference.digest;
                let recording = claim.update(|draft| {
                    operations(engine).iter().try_for_each(|id| match draft.journal().require(id)?.receipts().last() {
                        Some(NativeReceipt::Artifact { digest: recorded }) if recorded != digest => Err(DockerError::ImageChanged { image: app.id.to_string(), digest: recorded.clone() }.into()),
                        _ => Ok::<_, DeploymentError>(draft.journal_mut().complete(id, NativeReceipt::Artifact { digest: digest.clone() }, Timestamp::now())?),
                    })
                });
                recording.await?;
                Ok::<_, DeploymentError>((engine.machine.name().clone(), runnable))
            });
            acquiring.buffered(bound.get()).try_collect::<Vec<_>>().await
        }));
        acquired.await.into_iter().flatten_ok().collect()
    }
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
