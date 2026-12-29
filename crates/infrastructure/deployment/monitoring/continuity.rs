use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use futures::stream::{self, StreamExt};
use jiff::{SignedDuration, Timestamp, tz::TimeZone};
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;
use zirbana::Environment;
use zirbana::daemon::BACKUP;
use zirbana::errors::grouped;
use zirbana::monitoring::{DefaultAlert, Rehearsals};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Id, Kind};
use zirbana_backup::{Archive, Subject};
use zirbana_jobs::postgres::DeadLetterEvent;
use zirbana_monitoring::alerts::{AlertIdentity, CaptureReview, CaptureSchedule, Severity};
use zirbana_monitoring::storage::lifecycle::{Evaluation, EvaluationPage, Observation};
use zirbana_state::{Holder, Readers, StateFailure};

use super::{Message, central, enabled, exchange};
use crate::continuity::data::{self, Data};
use crate::continuity::{self, Backups, Database};
use crate::drift::{Difference, Field, Report};
use crate::host::{Host, Run};
use crate::machines::daemons::service_prefix;
use crate::operator::Operator;
use crate::plan;
use crate::requests::backups::ArchiveId;
use crate::services::postgres::queues::operator::Queues;
use crate::state::Snapshot;
use crate::{DeploymentError, errors::both};

// --- [VALUES] --------------------------------------------------------------------------

const REHEARSALS: &str = "monitoring-rehearsals";

// --- [TYPES] ---------------------------------------------------------------------------

struct Context<'run> {
    run: &'run Run,
    operator: Operator<'run>,
    named: &'run Environment,
    machine: &'run Id<{ Kind::Machine }>,
    state: Snapshot,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ArchiveHistory {
    reviewed: Option<CaptureReview>,
    pending: Option<CaptureReview>,
    rehearsal: Rehearsed,
}

struct Review<'listing> {
    source: &'listing Source,
    history: ArchiveHistory,
    archive: Option<&'listing Archive>,
    capture: Option<CaptureReview>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Rehearsed {
    rehearsal_began: Option<Timestamp>,
    scratch: Uuid,
    attempted: Option<Timestamp>,
    archive: Option<Uuid>,
    version: Option<String>,
    succeeded: Option<Timestamp>,
    failure: Option<String>,
}

enum Source {
    Database(Database),
    Data(Data),
}

impl Source {
    fn subject(&self, state: &Snapshot) -> Subject {
        match self {
            Self::Database(database) => database.subject(),
            Self::Data(data) => data::subject(&data::archived_owner(state, data.owner())),
        }
    }

    fn labels(&self) -> BTreeMap<String, String> {
        match self {
            Self::Database(database) => BTreeMap::from([("instance".to_owned(), database.instance.to_string()), ("database".to_owned(), database.name.clone())]),
            Self::Data(data) => BTreeMap::from([("resource".to_owned(), data.owner().to_string())]),
        }
    }
}

impl<'run> Context<'run> {
    async fn open(run: &'run Run, document: &'run Document, environment: &Name, host: &'run Host) -> Result<Option<Self>, DeploymentError> {
        let named = plan::environment(document, environment)?;
        let Some(machine) = central(named).filter(|_| enabled(named)) else { return Ok(None) };
        let operator = Operator::connecting(run, document, Some(named), host);
        let state = run.bounded(async || operator.state().await).await?;
        Ok(Some(Self { run, operator, named, machine, state }))
    }

    fn definition(&self, category: &str) -> String { format!("{}/{}/environment/{category}", self.operator.document.backend, self.named.id.name()) }

    fn rule(&self, default: DefaultAlert) -> Option<String> { super::rule(self.named.monitoring.as_ref().map(|monitor| &monitor.disabled), &self.named.alerts, default) }

    async fn observe(&self, category: &str, through: Timestamp, rules: impl IntoIterator<Item = String>, observations: Vec<Observation>, complete: bool) -> Result<(), DeploymentError> {
        let rules = rules.into_iter().collect::<BTreeSet<_>>();
        let complete = if complete { rules.clone() } else { BTreeSet::new() };
        let message = Message::Observe { definition: self.definition(category), evaluation: Evaluation { rules, complete, observations }, through };
        self.exchange(&message).await
    }

    async fn exchange<A: serde::de::DeserializeOwned>(&self, message: &Message) -> Result<A, DeploymentError> {
        self.run.renewed().bounded(async || exchange(&self.operator, self.named, &self.state, self.machine, message).await).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn share(environment: &zirbana_state::Environment, readers: &Readers, holder: &Holder) -> Result<(), StateFailure> {
    let records = environment.partition(REHEARSALS);
    let sharing = records.is_initialized().await?.then(|| records.share::<String, ArchiveHistory>(readers, holder));
    OptionFuture::from(sharing).await.transpose().map(drop)
}

pub(crate) async fn transfer(from: &zirbana_state::Environment, to: &zirbana_state::Environment, holder: &Holder) -> Result<(), StateFailure> {
    let records = from.partition(REHEARSALS);
    let copying = records.is_initialized().await?.then(async || records.transfer::<String, ArchiveHistory>(&to.partition(REHEARSALS), holder).await);
    OptionFuture::from(copying).await.transpose().map(drop)
}

pub(crate) async fn controller(run: &Run, document: &Document, environment: &Name, host: &Host, enrollment: Uuid, through: Timestamp, healthy: bool) -> Result<(), DeploymentError> {
    let named = plan::environment(document, environment)?;
    let Some(_) = named.monitoring.as_ref().and_then(|monitor| monitor.heartbeat.as_ref()) else { return Ok(()) };
    let Some(context) = Context::open(run, document, environment, host).await? else { return Ok(()) };
    context.exchange(&Message::ControllerHealth { enrollment, through, healthy }).await
}

pub(crate) async fn drift(run: &Run, document: &Document, environment: &Name, host: &Host, report: Report) -> Result<bool, DeploymentError> {
    let Some(context) = Context::open(run, document, environment, host).await? else { return Ok(true) };
    let rule = context.rule(DefaultAlert::Drift);
    let observations = rule
        .as_ref()
        .map(|rule| {
            Difference::coalesced(report.differences).filter(|difference| difference.fields.iter().any(Field::is_drifted)).map(move |difference| {
                let subject = iter::once(("address".to_owned(), difference.address.to_string())).chain(difference.subject.iter().map(|subject| ("subject".to_owned(), subject.clone()))).collect();
                Ok(Observation { rule: rule.clone(), subject, firing: Some(true), severity: Severity::Warning, evidence: serde_json::to_value(difference)? })
            })
        })
        .into_iter()
        .flatten()
        .collect::<Result<Vec<_>, serde_json::Error>>()?;
    let complete = report.unread.is_empty();
    let healthy = complete || rule.is_none();
    context.observe("drift", report.observed_at, rule, observations, complete).await.map(|()| healthy)
}

pub(crate) async fn dead_letters(run: &Run, document: &Document, environment: &Name, host: &Host) -> Result<(), DeploymentError> {
    #[derive(Serialize)]
    struct Evidence<'event> {
        #[serde(flatten)]
        event: &'event DeadLetterEvent,
        database: &'event Database,
    }

    let through = Timestamp::now();
    let Some(context) = Context::open(run, document, environment, host).await? else { return Ok(()) };
    let definition = context.definition("queue");
    let configured = context.rule(DefaultAlert::DeadJob);
    let rule = configured.clone().unwrap_or_else(|| DefaultAlert::DeadJob.to_string());
    let page = |page, pending| Message::ObservePage { definition: definition.clone(), rule: rule.clone(), page, through, pending };
    if configured.is_some() {
        let queues = Queues { operator: &context.operator, state: &context.state };
        queues
            .observe_dead(run, const { NonZero::new(100).unwrap() }, async |database, events| {
                let found = events
                    .iter()
                    .map(|event| {
                        let subject = BTreeMap::from([
                            ("instance".to_owned(), database.instance.to_string()),
                            ("database".to_owned(), database.name.clone()),
                            ("queue".to_owned(), event.queue.clone()),
                            ("job".to_owned(), event.id.to_string()),
                            ("finished".to_owned(), event.finished.to_string()),
                        ]);
                        let identity = event.released_at.is_none().then(|| (AlertIdentity { definition: definition.clone(), rule: rule.clone(), subject: subject.clone() }, event.id));
                        let evidence = serde_json::to_value(Evidence { event, database })?;
                        Ok((Observation { rule: rule.clone(), subject, firing: Some(true), severity: Severity::Error, evidence }, identity))
                    })
                    .collect::<Result<Vec<_>, serde_json::Error>>()?;
                let (observations, pending): (Vec<_>, Vec<_>) = found.into_iter().unzip();
                let pending = pending.into_iter().flatten().collect::<BTreeMap<_, _>>();
                let message = page(EvaluationPage::Observed(observations), pending.keys().cloned().collect());
                let delivered = context.exchange::<BTreeSet<AlertIdentity>>(&message).await?;
                Ok(delivered.iter().filter_map(|identity| pending.get(identity).copied()).collect())
            })
            .await?;
    }
    context.exchange::<BTreeSet<AlertIdentity>>(&page(EvaluationPage::Complete, Vec::new())).await.map(drop)
}

pub(crate) async fn archives(run: &Run, document: &Document, environment: &Name, host: &Host) -> Result<(), DeploymentError> {
    let Some(context) = Context::open(run, document, environment, host).await? else { return Ok(()) };
    let context = &context;
    let operator = &context.operator;
    let captures = context.named.backup.as_ref().and_then(|backups| backups.schedule).map(|policy| {
        let period = policy.every.0;
        let weekday = TimeZone::UTC.to_datetime(Timestamp::UNIX_EPOCH).weekday().to_sunday_zero_offset();
        let sunday = Timestamp::UNIX_EPOCH - SignedDuration::from_hours(24 * i64::from(weekday));
        let anchor = sunday + period.offset(&format!("{}{BACKUP}", service_prefix(&operator.project)));
        CaptureSchedule { anchor, every: period.into(), within: policy.limit().into(), keep: policy.keep.into() }
    });
    let rehearsals = context.named.monitoring.as_ref().and_then(|monitor| monitor.rehearsals.as_ref());
    let backup_rule = context.rule(DefaultAlert::BackupLate).zip(captures);
    let rehearsal_rule = context.rule(DefaultAlert::RehearsalLate).zip(rehearsals);
    let records = operator.store().await?.environment(environment).partition(REHEARSALS);
    let holder = operator.host.claimant("evaluate backup age and rehearsals");
    if backup_rule.is_none() && rehearsals.is_none() {
        let clear = records.is_initialized().await?.then(async || {
            let claim = records.claim::<String, ArchiveHistory>(zirbana_state::Scope::everything(), &holder).await?;
            let cleared = claim.update(|draft| claim.found().iter().try_for_each(|(key, _)| draft.set(key.clone(), None))).await;
            both(cleared.map_err(DeploymentError::from), claim.release().await.map_err(DeploymentError::from)).map(drop)
        });
        OptionFuture::from(clear).await.transpose()?;
        let through = Timestamp::now();
        let (backup, rehearsal) = tokio::join!(context.observe("backup", through, [], Vec::new(), true), context.observe("rehearsal", through, [], Vec::new(), true));
        return both(backup, rehearsal).map(drop);
    }
    let intent = plan::placement(document, context.named, &context.state.native())?;
    let instances = &intent.resources.instances;
    let databases = continuity::databases(instances).map(|(database, _)| Source::Database(database));
    let data = data::subjects(instances, context.named.volumes.iter().map(|volume| (&volume.id).into())).filter(|data| data.covered(&context.state)).map(Source::Data);
    let sources = databases.chain(data).map(|source| (source.subject(&context.state), source)).collect::<BTreeMap<_, _>>();
    let claim = records.claim::<String, ArchiveHistory>(zirbana_state::Scope::everything(), &holder).await?;
    let through = Timestamp::now();
    let (Backups { archives, unread, .. }, unavailable) = match continuity::backups(run, document, environment, host, None, None, false).await {
        Ok(backups) => (backups, None),
        Err(error) => (Backups::default(), Some(error)),
    };
    let by_subject = grouped::<_, _, Vec<_>>(archives.iter().map(|archive| (&archive.subject, [archive])));
    let unread_subjects = unread.iter().map(|archive| &archive.subject).collect::<BTreeSet<_>>();
    let evaluate = async {
        let (statuses, captures_due) = sources
            .iter()
            .map(|(subject, source)| {
                let key = serde_json::to_string(subject)?;
                let prior = claim.found().get(&key);
                let existing = prior.map_or_else(
                    || Rehearsed { rehearsal_began: None, scratch: Uuid::new_v4(), attempted: None, archive: None, version: None, succeeded: None, failure: None },
                    |history| history.rehearsal.clone(),
                );
                let rehearsal = Rehearsed { rehearsal_began: rehearsals.map(|_| existing.rehearsal_began.unwrap_or(through)), ..existing };
                let complete = unavailable.is_none() && !unread_subjects.contains(subject);
                let copies = by_subject.get(subject).into_iter().flatten().copied();
                let order = |archive: &&Archive| (archive.captured, archive.id);
                let restorable = copies.clone().filter(|archive| complete && data::former_until(archive).is_none()).max_by_key(order);
                let reviewed = backup_rule.as_ref().and_then(|(_, schedule)| prior?.reviewed.filter(|held| held.schedule == *schedule));
                let capture = backup_rule
                    .as_ref()
                    .map(|(rule, schedule)| {
                        let scheduled = copies.filter(|archive| archive.is_scheduled);
                        let latest = scheduled.clone().max_by_key(order);
                        let runs = scheduled.map(|archive| {
                            let started = archive.id.get_timestamp().and_then(|stamp| {
                                let (seconds, nanos) = stamp.to_unix();
                                Timestamp::UNIX_EPOCH.checked_add(Duration::new(seconds, nanos)).ok()
                            });
                            (started.unwrap_or(archive.captured), archive.captured)
                        });
                        let pending = prior.and_then(|history| history.pending).filter(|review| review.schedule == *schedule);
                        let review = pending.map_or_else(|| schedule.review(reviewed, through, runs, complete), Ok)?;
                        let evidence = json!({"source": subject, "archive": latest.map(|archive| archive.id), "captured": latest.map(|archive| archive.captured),
                        "missed": review.missed, "every": schedule.every, "within": schedule.within});
                        Ok::<_, DeploymentError>((review, Observation { rule: rule.clone(), subject: source.labels(), firing: review.firing, severity: Severity::Error, evidence }))
                    })
                    .transpose()?;
                let (capture, observation) = capture.unzip();
                let pending = capture.filter(|review| review.firing == Some(true) && reviewed.is_none_or(|previous| previous.firing != Some(true)));
                let history = ArchiveHistory { reviewed, pending, rehearsal };
                Ok(((key, Review { source, history, archive: restorable, capture }), observation))
            })
            .collect::<Result<(BTreeMap<_, _>, Vec<_>), DeploymentError>>()?;
        claim
            .update(|draft| {
                statuses.iter().try_for_each(|(key, review)| draft.set(key.clone(), Some(review.history.clone())))?;
                claim.found().iter().filter(|(key, _)| !statuses.contains_key(*key)).try_for_each(|(key, _)| draft.set(key.clone(), None))
            })
            .await?;
        let backup = context.observe("backup", through, backup_rule.iter().map(|(rule, _)| rule.clone()), captures_due.into_iter().flatten().collect(), true);
        let rehearsing = async {
            let Some(rehearsals) = rehearsals else { return context.observe("rehearsal", through, [], Vec::new(), true).await };
            let work = stream::iter(&statuses).map(async |(key, review)| {
                let updated = rehearse(context, rehearsals, review.source, review.history.rehearsal.clone(), review.archive, through).await;
                claim.set(key.clone(), Some(ArchiveHistory { rehearsal: updated.clone(), ..review.history })).await?;
                Ok::<_, DeploymentError>((review.source, updated))
            });
            let rehearsed = work.buffered(context.run.parallel.get()).collect::<Vec<_>>().await.into_iter().collect::<Result<Vec<_>, _>>()?;
            let now = Timestamp::now();
            let observations = rehearsal_rule
                .iter()
                .flat_map(|(rule, policy)| {
                    rehearsed.iter().map(move |(source, status)| Observation {
                        rule: rule.clone(),
                        subject: source.labels(),
                        firing: stale(status.succeeded, status.rehearsal_began.unwrap_or(through), now, policy.fresh_for.into()),
                        severity: Severity::Error,
                        evidence: json!({"source": source.subject(&context.state), "rehearsal": status, "freshFor": policy.fresh_for}),
                    })
                })
                .collect::<Vec<_>>();
            context.observe("rehearsal", now, rehearsal_rule.iter().map(|(rule, _)| rule.clone()), observations, true).await
        };
        let (backup, rehearsing) = tokio::join!(backup, rehearsing);
        let reported = async {
            backup?;
            claim
                .update(|draft| {
                    statuses.into_iter().try_for_each(|(key, review)| {
                        let Some(capture) = review.capture else { return Ok(()) };
                        let rehearsal = draft.get(&key).map_or(review.history.rehearsal, |current| current.rehearsal.clone());
                        draft.set(key, Some(ArchiveHistory { reviewed: Some(capture), pending: None, rehearsal }))
                    })
                })
                .await
                .map_err(DeploymentError::from)
        }
        .await;
        both(reported, rehearsing).map(drop)
    }
    .await;
    let released = claim.release().await.map_err(DeploymentError::from);
    DeploymentError::all(evaluate.err().into_iter().chain(released.err()).chain(unavailable).chain(unread.into_iter().map(|unread| DeploymentError::Unread(Box::new(unread)))))
}

fn stale(last: Option<Timestamp>, began: Timestamp, now: Timestamp, age: Duration) -> Option<bool> {
    let elapsed = now.duration_since(last.unwrap_or(began));
    let late = elapsed.unsigned_abs() >= age;
    (elapsed >= SignedDuration::ZERO && (last.is_some() || late)).then_some(late)
}

async fn rehearse(context: &Context<'_>, schedule: &Rehearsals, source: &Source, status: Rehearsed, archive: Option<&Archive>, through: Timestamp) -> Rehearsed {
    let Context { run, operator, named, machine, state } = context;
    let (environment, on) = (named.id.name(), schedule.on.as_ref().unwrap_or(machine).name());
    let period: Duration = zirbana::quantities::Duration::from(schedule.every).into();
    let is_due = status.attempted.is_none_or(|previous| through >= previous.saturating_add(period).unwrap_or(Timestamp::MAX));
    let Some(archive) = archive.filter(|_| is_due) else { return status };
    let within = schedule.within.or(Some(schedule.every.into()));
    let run = run.renewed().unlimited().within(within);
    let restored = match source {
        Source::Database(database) => {
            let selected = ArchiveId::Exact { id: archive.id, version: archive.version.clone() };
            Box::pin(continuity::verify(&run, operator.document, environment, operator.host, database, selected, Some(on))).await.map(drop)
        }
        Source::Data(data) => Box::pin(data::rehearsal::restore(&run, operator, state, data, archive, Some(on), status.scratch)).await,
    };
    Rehearsed {
        attempted: Some(through),
        archive: Some(archive.id),
        version: archive.version.clone(),
        succeeded: restored.as_ref().ok().map(|()| Timestamp::now()).or(status.succeeded),
        failure: restored.err().map(|error| error.to_string()),
        ..status
    }
}
