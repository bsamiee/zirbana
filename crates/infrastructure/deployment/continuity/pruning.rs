use core::{fmt, num::NonZero};
use std::collections::BTreeSet;

use futures::{StreamExt, future::OptionFuture, stream};
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::Serialize;
use uuid::Uuid;
use zirbana::environment::{BackupSchedule, Environment};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::quantities::Duration;
use zirbana::reference::{Address, Segment};
use zirbana_backup::{Archive, Repository, RepositoryError, Subject, Unread};
use zirbana_placement::services::{Instance, ServicePlacement};

use super::{Archives, data, databases, lost_machine, removal, service_restore};
use crate::{
    DeploymentError,
    accounts::requirements::Scope,
    host::{Host, Run},
    state::{Claim, Snapshot},
};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Pruned {
    pub applied: bool,
    pub archives: Vec<Expired>,
    pub unfinished_before: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unread: Vec<Unread>,
    pub failures: Vec<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Expired {
    pub service: String,
    pub name: String,
    pub id: Uuid,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

impl From<Archive> for Expired {
    fn from(Archive { subject: Subject { service, name }, id, version, .. }: Archive) -> Self { Self { service, name, id, version } }
}

impl Pruned {
    pub(crate) fn failures(self) -> impl Iterator<Item = DeploymentError> {
        self.unread.into_iter().map(|unread| DeploymentError::Unread(Box::new(unread))).chain(self.failures.into_iter().map(DeploymentError::Reported))
    }
}

impl fmt::Display for Pruned {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let verb = if self.applied { "Deleted" } else { "Delete" };
        self.archives.iter().try_for_each(|Expired { service, name, id, version }| writeln!(out, "{verb} {} of {service}/{name}", super::archive_id(*id, version.as_deref())))?;
        match &self.unfinished_before {
            Some(before) => writeln!(out, "Unfinished uploads before {before}")?,
            None => writeln!(out, "The archive store handles unfinished uploads through its own lifecycle policy")?,
        }
        self.unread.iter().try_for_each(|unread| writeln!(out, "{}", DeploymentError::Unread(Box::new(unread.clone()))))?;
        self.failures.iter().try_for_each(|failure| writeln!(out, "{failure}"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn subjects(instances: &[Instance<impl ServicePlacement>], named: &Environment, state: &Snapshot, pending: &BTreeSet<Address>) -> BTreeSet<Subject> {
    let scheduled = zirbana::errors::grouped::<_, _, BTreeSet<_>>(databases(instances).map(|(database, share)| (database, [&share.owner])));
    let databases = scheduled
        .into_iter()
        .filter(|(database, owners)| owners.iter().all(|owner| !pending.contains(*owner)) && removal::protection(state, &database.instance, &database.name).is_none())
        .map(|(database, _)| database.subject());
    let data = data::subjects(instances, named.volumes.iter().map(|volume| (&volume.id).into()))
        .filter(|data| !pending.contains(data.owner()) && data.covered(state) && removal::resource_protection(state, data.owner()).is_none())
        .map(|data| data::subject(&data::archived_owner(state, data.owner())));
    databases.chain(data).collect()
}

pub(crate) async fn prune(run: &Run, document: &Document, environment: &Name, host: &Host, apply: bool) -> Result<Pruned, DeploymentError> {
    let archives = Archives::open_for(run, document, environment, host, Scope::Prune).await?;
    let schedule = archives.policy.schedule.ok_or_else(|| zirbana::errors::Site::from(&archives.named.id).key("backup").refuse("archive retention needs a schedule with a retention period"))?;
    let read = async |state: &Snapshot, claim: Option<&Claim>| {
        let instances = crate::plan::placement(document, archives.named, &state.native())?.resources.instances;
        let pending = service_restore::affected(state)?.into_iter().chain(data::affected(state)?).chain(lost_machine::awaiting(state)?).collect();
        let subjects = subjects(&instances, archives.named, state, &pending);
        let deletion = run.bounded(async || archives.deletion().await).await?;
        let mut report = expire(run, &deletion, &subjects, schedule, claim.is_some()).await?;
        let retiring = claim.filter(|_| state.declared.is_some()).map(async |held| {
            let active = [service_restore::reservation(state)?, data::reservation(state)?].into_iter().flatten().chain(lost_machine::reservations(state)?).collect::<BTreeSet<_>>();
            let retiring = stream::iter(&subjects).map(async |subject| {
                run.bounded(async || {
                    let reservations = deletion.pending(subject).await?;
                    let abandoned = stream::iter(reservations.difference(&active)).then(async |&request| {
                        held.admit().await?;
                        Ok::<_, DeploymentError>(deletion.discard_reservation(subject, request).await?)
                    });
                    DeploymentError::all(abandoned.filter_map(async |result| result.err()).collect::<Vec<_>>().await)
                })
                .await
            });
            DeploymentError::all(retiring.buffer_unordered(run.parallel.get()).filter_map(async |result| result.err()).collect::<Vec<_>>().await)
        });
        report.failures.extend(OptionFuture::from(retiring).await.transpose().err().map(|error| error.to_string()));
        Ok(report)
    };
    if apply {
        let scope = zirbana_state::Scope::write([Address::from(Segment::Backup)]).reading([""]);
        archives.operator.claimed(run, scope, format_args!("backup prune {environment}"), async |claim| read(&claim.state(), Some(claim)).await).await
    } else {
        read(&run.bounded(async || archives.operator.state().await).await?, None).await
    }
}

pub(crate) async fn expire(run: &Run, storage: &Repository, subjects: &BTreeSet<Subject>, schedule: BackupSchedule, apply: bool) -> Result<Pruned, DeploymentError> {
    let now = Timestamp::now();
    let before = now.checked_sub(*Duration::from(schedule.every).as_ref()).unwrap_or(Timestamp::MIN);
    let can_cleanup = storage.can_discard_unfinished();
    let pruning = stream::iter(subjects).map(async |subject| {
        let scheduled = async || storage.prune(subject, schedule.keep.into(), NonZero::<usize>::MIN, data::former_until, apply).await.map_err(DeploymentError::from);
        let cleanup =
            (apply && can_cleanup).then(|| run.bounded(async || storage.discard_unfinished(subject, |_, received| received < before, NonZero::<usize>::MIN).await.map_err(DeploymentError::from)));
        let (expired, cleanup) = tokio::join!(run.bounded(scheduled), OptionFuture::from(cleanup));
        let (archives, unread, failed) = match expired {
            Ok((expired, unread)) => (expired, unread, Vec::new()),
            Err(DeploymentError::Repository(RepositoryError::Unremoved { removed, left, unsettled, unread })) => {
                let failures = left.into_iter().map(|(owner, id, error)| format!("{owner} {id}: {error}"));
                let markers = unsettled.into_iter().map(|(owner, id, error)| format!("{owner} {id} was deleted but its markers are unfinished: {error}"));
                (removed, unread, failures.chain(markers).collect())
            }
            Err(source) => (Vec::new(), Vec::new(), vec![source.to_string()]),
        };
        let failures = failed.into_iter().chain(cleanup.into_iter().filter_map(Result::err).map(|error| error.to_string()));
        (archives.into_iter().map(Expired::from).collect::<Vec<_>>(), unread, failures.collect::<Vec<_>>())
    });
    let (archives, unread, failures): (Vec<_>, Vec<_>, Vec<_>) = pruning.buffered(run.parallel.get()).collect().await;
    Ok(Pruned {
        applied: apply,
        archives: archives.into_iter().flatten().collect(),
        unfinished_before: can_cleanup.then(|| before.to_string()),
        unread: unread.into_iter().flatten().collect(),
        failures: failures.into_iter().flatten().collect(),
    })
}
