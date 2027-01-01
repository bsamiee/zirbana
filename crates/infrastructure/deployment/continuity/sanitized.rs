use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::{Itertools, chain};
use jiff::Timestamp;
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use uuid::Uuid;
use zirbana::View;
use zirbana::app::App;
use zirbana::environment::Environment;
use zirbana::errors::{Refusal, Site};
use zirbana::hosting::HostedService;
use zirbana::names::Name;
use zirbana::quantities::Interval;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::secrets;
use zirbana_backup::{Archive, Expiry, Problem, Repository, RepositoryError, Selection, Subject};
use zirbana_placement::services::{Instance, ServicePlacement, Share, ShareKind};
use zirbana_provisioning::errors::StepError;
use zirbana_state::{Claim, Scope};

use super::data::Captured;
use super::sources::{ArchiveSource, Sources, is_past};
use super::{Archives, CreatedArchives, branches};
use crate::accounts::Secrets;
use crate::accounts::credentials::Secret;
use crate::operator::Operator;
use crate::state::controllers::Fleet;
use crate::state::work::duties::ArchiveFolder;
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Attempt {
    at: Timestamp,
    failures: BTreeSet<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SUBJECTS]

pub(super) fn subjects(view: &View<'_>) -> BTreeSet<Subject> { view.apps().flat_map(App::copied).map(|owner| subject(&owner)).collect() }
pub(super) fn subject(owner: &Address) -> Subject { Subject { service: owner.to_string(), name: owner.kind().to_string() } }

pub(super) fn copied<'placed, P>(view: &View<'_>, instances: &'placed [Instance<P>]) -> impl Iterator<Item = (&'placed Instance<P>, Vec<&'placed Share>)> + use<'placed, P> {
    let subjects = subjects(view);
    let is_copied = move |share: &&'placed Share| matches!(share.kind, ShareKind::Database { .. }) && subjects.contains(&subject(&share.owner));
    instances.iter().map(move |instance| (instance, instance.shares.iter().filter(&is_copied).collect::<Vec<_>>())).filter(|(_, shares)| !shares.is_empty())
}

// --- [CONTROLLERS]

pub fn sanitizing<'placement>(
    environment: &Environment,
    servers: impl IntoIterator<Item = (&'placement Name, Option<&'placement HostedService>)>,
    controllers: &BTreeMap<Id<{ Kind::Machine }>, Option<Secrets>>,
) -> Result<(), NEVec<Refusal>> {
    let (id, at) = (&environment.id, Site::from(&environment.id).keys(&["backup", "sanitized"]));
    let servers = servers.into_iter().map(|(name, offering)| (Address::from(Segment::Instance(name.clone())), offering)).collect::<BTreeMap<_, _>>();
    let absent = controllers.is_empty().then(|| {
        at.clone().refuse(format!(
            "a controller makes the archives and branches of {} on this schedule, and {id} has none. Enroll one with `zirbana controller install`, which needs a shared `state`, \
            or leave this out and run `backup create {} --sanitized` yourself",
            servers.keys().format(" and "),
            id.name()
        ))
    });
    let stores = environment.backup.iter().flat_map(|backups| chain!([Secret::from(&backups.store)], backups.branches.as_ref().and_then(Secret::of_service)));
    let logins = servers.iter().filter_map(|(server, offering)| Some((Secret::of_service((*offering)?)?, server.clone())));
    let logins = logins.chain(stores.map(|login| (login, Address::from(id)))).collect::<BTreeSet<_>>();
    let known = controllers.iter().filter_map(|(machine, held)| Some((machine, held.as_ref()?)));
    let lacking = known.cartesian_product(&logins).filter(|((_, held), (login, _))| !login.is_supplied(held)).map(|((machine, _), (login, reader))| {
        let reason = format!(
            "the controller on {machine} makes archives and branches on this schedule and does not get the {login} of {reader}. Put it into the file that `zirbana controller install` takes \
            with `--credentials`, or into the source that `secrets` names for suppliers"
        );
        Refusal { related: vec![Site::from(machine), Site::from(reader.clone())], ..at.clone().refuse(reason) }
    });
    NEVec::try_from_vec(absent.into_iter().chain(lacking).collect()).map_or(Ok(()), Err)
}

// --- [SCHEDULE]

impl Operator<'_> {
    pub(crate) async fn require_sanitizing<P: ServicePlacement>(&self, instances: &[Instance<P>]) -> Result<(), DeploymentError> {
        let Some(policy) = self.environment.backup.as_ref().filter(|policy| policy.sanitized.is_some()) else { return Ok(()) };
        let servers = copied(self, instances).map(|(instance, _)| (instance.name(), instance.hosting.provider()));
        let servers = servers.filter(|(_, offering)| offering.is_some() || policy.branches.is_some()).collect::<BTreeMap<_, _>>();
        if servers.is_empty() {
            return Ok(());
        }
        let enrolled = self.document.state.as_ref().map(async |_| {
            let fleet = Fleet::open(self.partition().await?).await?;
            let enrollment = fleet.read().await?;
            let members = fleet.members(&enrollment).filter(|(machine, _)| self.require(*machine).is_ok());
            Ok::<_, DeploymentError>(members.map(|(machine, member)| (machine.clone(), member.settings.credentials.is_some())).collect::<Vec<_>>())
        });
        let enrolled = OptionFuture::from(enrolled).await.transpose()?.unwrap_or_default();
        let shared = match self.secret_sources().suppliers {
            secrets::Source::Environment {} => None,
            source => Some(Secrets::read(source, &self.run.reads, self.host).await?),
        };
        let known = |has_file: bool| shared.clone().or_else(|| (!has_file).then(|| Secrets::new(BTreeMap::new(), true)));
        let controllers = enrolled.into_iter().map(|(machine, has_file)| (machine, known(has_file))).collect();
        sanitizing(self.environment, servers, &controllers).map_err(DeploymentError::from)
    }

    pub(crate) async fn sanitize_archives(&self) -> Result<(), DeploymentError> {
        const ATTEMPTS: &str = "sanitized-archives";
        let Some(schedule) = self.environment.backup.as_ref().and_then(|policy| policy.sanitized) else { return Ok(()) };
        let limited = || self.run.unlimited().renewed().within(Some(schedule.limit()));
        let run = &limited();
        let operator = &self.with_run(run);
        let (archives, state) = (Archives::open(operator)?, &operator.state().await?);
        let instances = state.intent(self)?.resources.instances;
        let hosted = instances.iter().filter(|instance| instance.hosting.provider().is_some());
        let Sources { found, unread, .. } = operator.sources(ArchiveFolder::Sanitized, hosted, [], state, None).await;
        let is_branched = archives.policy.branches.is_some() && copied(self, &instances).next().is_some();
        if found.is_empty() && unread.is_empty() && !is_branched {
            return Ok(());
        }
        let servers = found.chunk_by(ArchiveSource::is_made_with).filter_map(|sources| Some((sources.first()?.data.server(state)?, sources))).collect::<BTreeMap<_, _>>();
        let (root, holder) = (branches::root(), self.run.claimant("make sanitized archives on schedule"));
        let attempts = operator.partition().await?.child(ATTEMPTS).claim::<Address, Attempt>(Scope::everything(), &holder).await?;
        let working = attempts.during(async |claim| {
            let making = archives.with_archiver(ArchiveFolder::Sanitized, Expiry::Scheduled, async |archiver| {
                let copying = stream::iter(&servers).then(async |(server, &sources)| {
                    let run = &limited();
                    attempt(claim, server, schedule.every, archiver.is_due(run, sources, state, schedule.every), operator.with_run(run).make(archiver, sources, state)).await
                });
                let copied = copying.collect::<Vec<_>>().await;
                let renewing = async {
                    let run = &limited();
                    let archives = Archives::open(&operator.with_run(run))?;
                    let is_behind = archives.are_branches_behind(&archiver.repository, state, &instances, schedule.every);
                    attempt(claim, &root, schedule.every, is_behind, Box::pin(archives.renew_branches(&instances))).await
                };
                Ok::<_, DeploymentError>(copied.into_iter().chain([renewing.await]).filter_map(Result::err).collect::<Vec<_>>())
            });
            let failed = making.await?;
            let is_current = |subject: &Address| servers.contains_key(subject) || is_branched && *subject == root;
            let left = claim.update(|attempts| {
                attempts.retain(|subject, _| is_current(subject));
                attempts.iter().flat_map(|(_, attempt)| &attempt.failures).map(|reason| DeploymentError::reported(FailureClass::Unavailable, reason.as_str())).collect::<Vec<_>>()
            });
            DeploymentError::all(chain!(unread, failed, left.await?))
        });
        Box::pin(working).await
    }
}

async fn attempt(
    claim: &Claim<Address, Attempt>,
    subject: &Address,
    every: Interval,
    is_due: impl Future<Output = Result<bool, DeploymentError>>,
    making: impl Future<Output = CreatedArchives>,
) -> Result<(), DeploymentError> {
    if claim.found().get(subject).is_some_and(|failed| !is_past(failed.at, every)) || !is_due.await? {
        return Ok(());
    }
    let begun = Attempt { at: Timestamp::now(), failures: BTreeSet::from(["the controller ended while it made sanitized archives".to_owned()]) };
    claim.set(subject.clone(), Some(begun.clone())).await?;
    let is_unattempted = |failure: &DeploymentError| failure.is_postponed() && failure.pending().is_none();
    let (postponed, failed): (Vec<_>, Vec<_>) = making.await.failures.into_iter().partition(is_unattempted);
    if let postponed @ Err(_) = DeploymentError::all(postponed) {
        let restored = claim.set(subject.clone(), claim.found().get(subject).cloned()).await;
        return DeploymentError::cleaned(postponed, restored.map_err(DeploymentError::from));
    }
    let failures = failed.iter().map(ToString::to_string).collect();
    Ok(claim.set(subject.clone(), Some(Attempt { failures, ..begun }).filter(|attempt| !attempt.failures.is_empty())).await?)
}

// --- [FINDING]

impl Operator<'_> {
    pub(crate) async fn latest_sanitized(&self, resources: &BTreeSet<Address>) -> Result<Vec<(Address, Archive)>, DeploymentError> {
        self.each_sanitized(resources, async |repository, subject| Ok(repository.find(subject, &Selection::Latest).await?)).await
    }

    pub(crate) async fn download_sanitized(&self, resources: &BTreeSet<Address>) -> Result<Vec<(Address, Uuid, Captured)>, DeploymentError> {
        Ok(self.each_sanitized(resources, read).await?.into_iter().map(|(owner, (id, captured))| (owner, id, captured)).collect())
    }

    async fn each_sanitized<T>(&self, resources: &BTreeSet<Address>, read: impl AsyncFn(&Repository, &Subject) -> Result<Option<T>, DeploymentError>) -> Result<Vec<(Address, T)>, DeploymentError> {
        let (archives, environment) = (Archives::open(&self.as_caller())?, self.name());
        let finding = self.run.bounded(async || {
            let repository = archives.folder(ArchiveFolder::Sanitized).await?;
            let reading = stream::iter(resources).map(async |owner| Ok::<_, DeploymentError>(read(&repository, &subject(owner)).await?.map(|found| (owner.clone(), found))));
            reading.buffered(self.run.parallel.get()).try_filter_map(async |found| Ok(found)).try_collect::<Vec<_>>().await
        });
        let found = finding.await?;
        (!found.is_empty())
            .then_some(found)
            .ok_or_else(|| DeploymentError::refused(environment, format_args!("has no sanitized archive of these resources. `backup create {environment} --sanitized` makes one")))
    }
}

pub(super) async fn read(repository: &Repository, subject: &Subject) -> Result<Option<(Uuid, Captured)>, DeploymentError> {
    loop {
        let Some(archive) = repository.find(subject, &Selection::Latest).await? else { return Ok(None) };
        match repository.download(&archive, NamedTempFile::new()?).await {
            Err(RepositoryError::Archive { problem: Problem::Missing, .. }) => {}
            downloaded => return Ok(Some((archive.id.uuid, Captured { at: archive.captured, contents: archive.read_description()?, file: downloaded?.file }))),
        }
    }
}
