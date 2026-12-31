use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use uuid::Uuid;
use zirbana::errors::Site;
use zirbana::quantities;
use zirbana::reference::Address;
use zirbana::secrets;
use zirbana::values::View;
use zirbana_backup::{Archive, Expiry, Problem, Repository, RepositoryError, Selection, Subject, Versions};
use zirbana_placement::services::{Instance, ServicePlacement, ShareKind};
use zirbana_provisioning::errors::StepError;
use zirbana_state::Claim;

use super::data::Captured;
use super::sources::Sources;
use super::{Archives, Backups, CreatedArchives, branches, listed_in, refused};
use crate::accounts::Secrets;
use crate::accounts::requirements::sanitizing;
use crate::definition::target::placement;
use crate::operator::Operator;
use crate::state::controllers::Fleet;
use crate::state::work::duties::ArchiveFolder;
use crate::{DeploymentError, FailureClass};

// --- [VALUES] --------------------------------------------------------------------------

const ATTEMPTS: &str = "sanitized-archives";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Attempt {
    at: Timestamp,
    failures: BTreeSet<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn subjects(view: &View<'_>) -> BTreeSet<Subject> {
    let requests = view.apps().flat_map(|app| app.resources.iter().map(move |(key, request)| (app, key, request)));
    requests.filter(|(.., request)| request.is_copied()).map(|(app, key, request)| subject(&request.address(&app.id, key))).collect()
}

pub(super) fn subject(owner: &Address) -> Subject { Subject { service: owner.to_string(), name: owner.kind().to_string() } }

pub(super) fn copied<'placed, P>(view: &View<'_>, instances: &'placed [Instance<P>]) -> impl Iterator<Item = (&'placed Instance<P>, Vec<&'placed Address>)> + use<'placed, P> {
    let subjects = subjects(view);
    let owners = move |instance: &'placed Instance<P>| {
        let databases = instance.shares.iter().filter(|share| matches!(share.kind, ShareKind::Database { .. }));
        databases.map(|share| &share.owner).filter(|owner| subjects.contains(&subject(owner))).collect::<Vec<_>>()
    };
    instances.iter().map(move |instance| (instance, owners(instance))).filter(|(_, owners)| !owners.is_empty())
}

// --- [MAKING]

async fn attempted(claim: &Claim<Address, Attempt>, subject: &Address, work: impl AsyncFnOnce() -> Result<CreatedArchives, DeploymentError>) -> Result<(), DeploymentError> {
    let begun = Attempt { at: Timestamp::now(), failures: BTreeSet::from(["the controller ended while it made sanitized archives".to_owned()]) };
    claim.set(subject.clone(), Some(begun.clone())).await?;
    let failures = work().await.map_or_else(|error| vec![error], |made| made.failures);
    let is_unattempted = |failure: &DeploymentError| failure.is_postponed() && failure.pending().is_none();
    let (postponed, failed): (Vec<_>, Vec<_>) = failures.into_iter().partition(is_unattempted);
    if let postponed @ Err(_) = DeploymentError::all(postponed) {
        let restored = claim.set(subject.clone(), claim.found().get(subject).cloned()).await;
        return DeploymentError::cleaned(postponed, restored.map_err(DeploymentError::from));
    }
    let failures = failed.into_iter().map(|failure| Report::new(failure).to_string()).collect();
    Ok(claim.set(subject.clone(), Some(Attempt { failures, ..begun }).filter(|attempt| !attempt.failures.is_empty())).await?)
}

impl Operator<'_> {
    // --- [SCHEDULE]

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
            source => Some(Secrets::read(source, self.host).await?),
        };
        let known = |has_file: bool| shared.clone().or_else(|| (!has_file).then(|| Secrets::new(BTreeMap::new(), true)));
        let controllers = enrolled.into_iter().map(|(machine, has_file)| (machine, known(has_file))).collect();
        sanitizing(self.environment, servers, &controllers).map_err(|refusals| DeploymentError::Refused { refusals, environment: None })
    }

    pub(crate) async fn sanitize_archives(&self) -> Result<(), DeploymentError> {
        let Some(schedule) = self.environment.backup.as_ref().and_then(|policy| policy.sanitized) else { return Ok(()) };
        let limited = || self.run.unlimited().renewed().within(Some(schedule.limit()));
        let run = &limited();
        let operator = &self.with_run(run);
        let archives = Archives::open(operator)?;
        let recorded = operator.state().await?;
        let instances = placement(self.document, self.environment, &recorded.native())?.resources.instances;
        let (servers, others): (Vec<_>, Vec<_>) = copied(self, &instances).partition(|(instance, _)| instance.hosting.provider().is_some());
        let is_branched = archives.policy.branches.is_some() && !(servers.is_empty() && others.is_empty());
        if servers.is_empty() && !is_branched {
            return Ok(());
        }
        let archiver = &run.bounded(async || archives.archiver(ArchiveFolder::Sanitized, Expiry::Scheduled).await).await?;
        let holder = self.host.claimant("make sanitized archives on schedule");
        let claim = operator.partition().await?.child(ATTEMPTS).claim::<Address, Attempt>(zirbana_state::Scope::everything(), &holder).await?;
        let every = Duration::from(quantities::Duration::from(schedule.every));
        let is_past = |at: Timestamp| Timestamp::now().duration_since(at).unsigned_abs() >= every;
        let may_repeat = |subject: &Address| claim.found().get(subject).is_none_or(|failed| is_past(failed.at));
        let working = async {
            let listed = run.bounded(async || Ok::<_, DeploymentError>(archiver.repository.list(None, Versions::Current).await?)).await?.archives;
            let current = listed.into_iter().filter(|archive| archive.expiry == Expiry::Scheduled && !is_past(archive.captured)).map(|archive| archive.subject).collect::<BTreeSet<_>>();
            let servers = servers.iter().map(|(instance, owners)| (recorded.services.address(instance.name()), (*instance, owners))).collect::<BTreeMap<_, _>>();
            let due = servers.iter().filter(|(server, (_, owners))| may_repeat(server) && owners.iter().any(|owner| !current.contains(&subject(owner))));
            let copying = stream::iter(due).then(async |(server, &(instance, _))| {
                let run = &limited();
                let operator = &operator.with_run(run);
                let copying = async || {
                    let Sources { found, unread, .. } = operator.sources(ArchiveFolder::Sanitized, [instance], [], &recorded, None).await;
                    Ok::<_, DeploymentError>(Box::pin(operator.sanitize_server_copy(&recorded, &found, archiver)).await.lacking(unread))
                };
                attempted(&claim, server, copying).await
            });
            let copied = copying.collect::<Vec<_>>().await;
            let root = branches::root();
            let renewing = (is_branched && may_repeat(&root)).then(async || {
                let run = &limited();
                let archives = Archives::open(&operator.with_run(run))?;
                let renew = async || Ok::<_, DeploymentError>(Box::pin(archives.renew_branches(&instances, CreatedArchives::default())).await);
                if archives.are_branches_behind(&archiver.repository, &recorded, &instances, is_past).await? { attempted(&claim, &root, renew).await } else { Ok(()) }
            });
            let renewed = OptionFuture::from(renewing).await.unwrap_or(Ok(()));
            let is_current = |subject: &Address| servers.contains_key(subject) || is_branched && *subject == root;
            let state = claim.state();
            let (current, former): (Vec<_>, Vec<_>) = state.iter().partition(|(subject, _)| is_current(subject));
            claim.update(|draft| former.into_iter().try_for_each(|(subject, _)| draft.set(subject.clone(), None))).await?;
            let failures = current.into_iter().flat_map(|(_, attempt)| &attempt.failures).map(|reason| DeploymentError::reported(FailureClass::Unavailable, reason));
            DeploymentError::all(copied.into_iter().chain([renewed]).filter_map(Result::err).chain(failures))
        };
        let worked = Box::pin(run.settling(working, archiver.repository.finished())).await;
        claim.during(async |_| worked.map(drop)).await
    }

    // --- [FINDING]

    pub(crate) async fn sanitized_archives(&self, owner: Option<&Address>, versions: Versions) -> Result<Backups, DeploymentError> {
        let stores = Archives::every(self, &self.state().await?)?;
        listed_in(&stores, async |archives| Ok(archives.sanitized().await?.list(owner.map(subject).as_ref(), versions).await?)).await
    }

    pub(crate) async fn latest_sanitized(&self, resources: &BTreeSet<Address>) -> Result<Vec<(Address, Archive)>, DeploymentError> {
        self.each_sanitized(resources, async |repository, subject| Ok(repository.select(subject, &Selection::Latest).await?)).await
    }

    pub(crate) async fn download_sanitized(&self, resources: &BTreeSet<Address>) -> Result<Vec<(Address, Uuid, Captured)>, DeploymentError> {
        Ok(self.each_sanitized(resources, read).await?.into_iter().map(|(owner, (id, captured))| (owner, id, captured)).collect())
    }

    async fn each_sanitized<T>(&self, resources: &BTreeSet<Address>, read: impl AsyncFn(&Repository, &Subject) -> Result<Option<T>, DeploymentError>) -> Result<Vec<(Address, T)>, DeploymentError> {
        let (named, environment) = (self.environment, self.name());
        let policy = named.backup.as_ref().ok_or_else(|| Site::from(&named.id).refuse("declares no `backup`, so it has no sanitized archives"))?;
        let finding = self.run.bounded(async || {
            let repository = self.as_caller().archive_folder(ArchiveFolder::Sanitized, &policy.store).await?;
            let reading = stream::iter(resources).map(async |owner| Ok::<_, DeploymentError>(read(&repository, &subject(owner)).await?.map(|found| (owner.clone(), found))));
            reading.buffered(self.run.parallel.get()).try_filter_map(async |found| Ok(found)).try_collect::<Vec<_>>().await
        });
        let found = finding.await?;
        (!found.is_empty()).then_some(found).ok_or_else(|| refused(environment, format_args!("has no sanitized archive of these resources. `backup create {environment} --sanitized` makes one")))
    }
}

pub(super) async fn read(repository: &Repository, subject: &Subject) -> Result<Option<(Uuid, Captured)>, DeploymentError> {
    loop {
        let Some(archive) = repository.select(subject, &Selection::Latest).await? else { return Ok(None) };
        match repository.download(&archive, NamedTempFile::new()?).await {
            Err(RepositoryError::Archive { problem: Problem::Missing, .. }) => {}
            downloaded => return Ok(Some((archive.id, Captured { at: archive.captured, contents: archive.read_description()?, file: downloaded? }))),
        }
    }
}
