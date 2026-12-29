use core::{fmt, num::NonZero};
use std::collections::BTreeSet;

use futures::{StreamExt, TryStreamExt, future::OptionFuture, stream};
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::environment::{BackupSchedule, Environment};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::quantities::Duration;
use zirbana::reference::{Address, Segment};
use zirbana_backup::{Archive, Listing, Repository, Subject, Unread};
use zirbana_placement::services::{Instance, ServicePlacement};

use super::data::{self, Data, Database};
use super::{Archives, Folder, lost_machine, recovery, removal, sanitized};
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

#[derive(Serialize, Deserialize)]
pub(crate) struct Kept {
    pub(super) folder: Folder,
    schedule: BackupSchedule,
    pub(super) subjects: BTreeSet<Subject>,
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

pub(crate) fn kept(document: &Document, instances: &[Instance<impl ServicePlacement>], named: &Environment, state: &Snapshot, pending: &BTreeSet<Address>) -> Vec<Kept> {
    let policy = named.backup.as_ref();
    let archives = policy.and_then(|policy| policy.schedule).map(|schedule| Kept { folder: Folder::Backups, schedule, subjects: subjects(instances, named, state, pending) });
    let sanitized = policy.and_then(|policy| policy.sanitized).map(|schedule| Kept { folder: Folder::Sanitized, schedule, subjects: sanitized::subjects(document, named) });
    archives.into_iter().chain(sanitized).collect()
}

fn subjects(instances: &[Instance<impl ServicePlacement>], named: &Environment, state: &Snapshot, pending: &BTreeSet<Address>) -> BTreeSet<Subject> {
    let sources = data::sources(data::declared(instances, super::volumes(named)));
    let kept = |data: &Data| match data {
        Data::Database(Database { instance, name }) | Data::Keys { instance, namespace: name } => removal::protection(state, instance, name),
        Data::Bucket { owner, .. } | Data::Volume(owner) => removal::resource_protection(state, owner),
    };
    let expiring = sources.into_iter().filter(|(data, owners)| owners.is_disjoint(pending) && data.covered(state) && kept(data).is_none());
    expiring.map(|(data, _)| data.subject(state)).collect()
}

pub(crate) async fn prune(run: &Run, document: &Document, environment: &Name, host: &Host, apply: bool) -> Result<Pruned, DeploymentError> {
    let archives = Archives::open_for(run, document, environment, host, Scope::Prune).await?;
    let has_schedule = archives.policy.schedule.or(archives.policy.sanitized).is_some();
    has_schedule.ok_or_else(|| zirbana::errors::Site::from(&archives.named.id).key("backup").refuse("archive retention needs a schedule with a retention period"))?;
    let read = async |state: &Snapshot, claim: Option<&Claim>| {
        let instances = crate::definition::target::placement(document, archives.named, &state.native())?.resources.instances;
        let pending = recovery::affected(state)?.into_iter().chain(lost_machine::awaiting(state)?).collect();
        let opening = stream::iter(kept(document, &instances, archives.named, state, &pending)).then(async |kept| Ok::<_, DeploymentError>((archives.deletion(kept.folder).await?, kept)));
        let kept = run.bounded(async || opening.try_collect::<Vec<_>>().await).await?;
        let mut report = expire(run, &kept, claim.is_some()).await?;
        let retiring = claim.filter(|_| state.declared.is_some()).map(async |held| {
            let active = recovery::reservation(state)?.into_iter().chain(lost_machine::reservations(state)?).collect::<BTreeSet<_>>();
            let reserved = kept.iter().filter(|(_, kept)| matches!(kept.folder, Folder::Backups)).flat_map(|(deletion, kept)| kept.subjects.iter().map(move |subject| (deletion, subject)));
            let retiring = stream::iter(reserved).map(async |(deletion, subject)| {
                run.bounded(async || {
                    let reservations = deletion.reservations(subject).await?;
                    let abandoned = stream::iter(reservations.difference(&active)).then(async |&request| {
                        held.admit().await?;
                        Ok::<_, DeploymentError>(deletion.release(subject, request).await?)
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

pub(super) async fn expire(run: &Run, kept: &[(Repository, Kept)], apply: bool) -> Result<Pruned, DeploymentError> {
    let now = Timestamp::now();
    let longest = kept.iter().map(|(_, kept)| Duration::from(kept.schedule.every)).max();
    let before = longest.and_then(|every| now.checked_sub(*every.as_ref()).ok()).unwrap_or(Timestamp::MIN);
    let can_cleanup = kept.iter().any(|(storage, _)| storage.can_discard_unfinished());
    let expiring = kept.iter().flat_map(|(storage, Kept { schedule, subjects, .. })| subjects.iter().map(move |subject| (storage, schedule, subject)));
    let pruning = stream::iter(expiring).map(async |(storage, schedule, subject)| {
        let scheduled = async || {
            let keep = schedule.keep.into();
            Ok::<_, DeploymentError>(if apply {
                let zirbana_backup::Pruned { archives, failures, unread } = storage.prune(subject, keep, NonZero::<usize>::MIN).await?;
                (archives, unread, failures)
            } else {
                let Listing { archives, unread } = storage.expired(subject, keep, NonZero::<usize>::MIN).await?;
                (archives, unread, Vec::new())
            })
        };
        let cleanup =
            (apply && can_cleanup).then(|| run.bounded(async || storage.discard_unfinished(subject, |_, received| received < before, NonZero::<usize>::MIN).await.map_err(DeploymentError::from)));
        let (expired, cleanup) = tokio::join!(run.bounded(scheduled), OptionFuture::from(cleanup));
        let (archives, unread, failed) = match expired {
            Ok((archives, unread, failures)) => (archives, unread, failures.into_iter().map(|(archive, error)| format!("{} {}: {error}", archive.subject, archive.id)).collect()),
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
