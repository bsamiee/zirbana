use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use futures::stream::{self, StreamExt};
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp, tz::TimeZone};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana::Environment;
use zirbana::daemon::BACKUP;
use zirbana::errors::grouped;
use zirbana::monitoring::{DefaultAlert, Rehearsals};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Id, Kind};
use zirbana_backup::{Archive, Expiry, Versions};
use zirbana_jobs::postgres::DeadLetterEvent;
use zirbana_monitoring::InvalidSetting;
use zirbana_monitoring::alerts::{Alert, AlertIdentity, AlertState, Coverage, Evaluation, Severity};
use zirbana_monitoring::captures::{Capture, CaptureReview, CaptureSchedule};
use zirbana_state::{Holder, Readers, StateFailure};

use super::{Message, central, enabled, exchange};
use crate::DeploymentError;
use crate::changes::comparison::{Difference, Field};
use crate::continuity::data::{self, Data};
use crate::continuity::{self, ArchiveId, Backups, Database, rehearsal};
use crate::errors::both;
use crate::host::{Host, Run};
use crate::machines::daemons::service_prefix;
use crate::operator::Operator;
use crate::plan::drift::Report;
use crate::services::postgres::queues::operator::Queues;
use crate::state::Snapshot;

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
    rehearsal: Rehearsal,
}

impl ArchiveHistory {
    fn review(prior: Option<&Self>, schedule: Option<CaptureSchedule>, captures: Option<impl IntoIterator<Item = Capture>>, rehearses: bool, through: Timestamp) -> (Self, Option<CaptureReview>) {
        let of_schedule = |review: Option<CaptureReview>| review.filter(|review| schedule == Some(review.schedule));
        let is_firing = |review: &CaptureReview| review.state == AlertState::Firing;
        let reviewed = of_schedule(prior.and_then(|history| history.reviewed));
        let pending = of_schedule(prior.and_then(|history| history.pending));
        let capture = schedule.map(|schedule| pending.unwrap_or_else(|| schedule.review(reviewed, captures, through)));
        let rehearsal = prior.map_or_else(Rehearsal::new, |history| history.rehearsal.clone());
        let rehearsal = Rehearsal { began: rehearses.then(|| rehearsal.began.unwrap_or(through)), ..rehearsal };
        let pending = capture.filter(is_firing).filter(|_| !reviewed.as_ref().is_some_and(is_firing));
        (Self { reviewed: reviewed.or(capture), pending, rehearsal }, capture)
    }
}

struct Review<'listing> {
    source: &'listing Data,
    history: ArchiveHistory,
    archive: Option<&'listing Archive>,
    capture: Option<CaptureReview>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Rehearsal {
    began: Option<Timestamp>,
    scratch: Uuid,
    attempted: Option<Timestamp>,
    archive: Option<Uuid>,
    version: Option<String>,
    succeeded: Option<Timestamp>,
    failure: Option<String>,
}

impl Rehearsal {
    fn new() -> Self { Self { began: None, scratch: Uuid::new_v4(), attempted: None, archive: None, version: None, succeeded: None, failure: None } }

    fn state(&self, through: Timestamp, now: Timestamp, fresh_for: Duration) -> AlertState {
        let age = now.duration_since(self.succeeded.or(self.began).unwrap_or(through));
        AlertState::decided(age >= SignedDuration::try_from(fresh_for).unwrap_or(SignedDuration::MAX), self.succeeded.is_none() || age < SignedDuration::ZERO)
    }
}

fn labels(data: &Data) -> BTreeMap<String, String> {
    match data {
        Data::Database(Database { instance, name }) | Data::Keys { instance, namespace: name } =>
            BTreeMap::from([("instance".to_owned(), instance.to_string()), ("database".to_owned(), name.clone())]),
        Data::Bucket { owner, .. } | Data::Volume(owner) => BTreeMap::from([("resource".to_owned(), owner.to_string())]),
    }
}

impl<'run> Context<'run> {
    async fn open(run: &'run Run, document: &'run Document, environment: &Name, host: &'run Host) -> Result<Option<Self>, DeploymentError> {
        let named = crate::definition::target::environment(document, environment)?;
        let Some(machine) = central(named).filter(|_| enabled(named)) else { return Ok(None) };
        let operator = Operator::connecting(run, document, Some(named), host);
        let state = run.bounded(async || operator.state().await).await?;
        Ok(Some(Self { run, operator, named, machine, state }))
    }

    fn definition(&self, category: &str) -> String { format!("{}/{}/environment/{category}", self.operator.document.backend, self.named.id.name()) }

    fn rule(&self, default: DefaultAlert) -> Option<String> { super::rule(self.named.monitoring.as_ref().map(|monitor| &monitor.disabled), &self.named.alerts, default) }

    async fn observe(&self, category: &str, through: Timestamp, evaluation: Evaluation<Value>) -> Result<(), DeploymentError> {
        let message = Message::Observe { definition: self.definition(category), evaluation, through, awaited: Vec::new() };
        self.exchange::<BTreeSet<AlertIdentity>>(&message).await.map(drop)
    }

    fn capture_schedule(&self) -> Result<Option<CaptureSchedule>, InvalidSetting> {
        let policy = self.named.backup.as_ref().and_then(|backups| backups.schedule);
        let schedule = policy.map(|policy| {
            let period = policy.every.0;
            let weekday = TimeZone::UTC.to_datetime(Timestamp::UNIX_EPOCH).weekday().to_sunday_zero_offset();
            let sunday = Timestamp::UNIX_EPOCH - SignedDuration::from_hours(24 * i64::from(weekday));
            let anchor = sunday + period.offset(&format!("{}{BACKUP}", service_prefix(&self.operator.project)));
            CaptureSchedule::new(anchor, period.into(), policy.limit().into(), policy.keep.into())
        });
        schedule.transpose()
    }

    async fn forget_archives(&self, records: &zirbana_state::Environment, holder: &Holder) -> Result<(), DeploymentError> {
        if records.is_initialized().await? {
            let claim = records.claim::<String, ArchiveHistory>(zirbana_state::Scope::everything(), holder).await?;
            let cleared = claim.update(|draft| claim.found().iter().try_for_each(|(key, _)| draft.set(key.clone(), None))).await;
            both(cleared.map_err(DeploymentError::from), claim.release().await.map_err(DeploymentError::from))?;
        }
        let through = Timestamp::now();
        let (backup, rehearsal) = tokio::join!(self.observe("backup", through, Evaluation::default()), self.observe("rehearsal", through, Evaluation::default()));
        both(backup, rehearsal).map(drop)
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
    let named = crate::definition::target::environment(document, environment)?;
    let Some(_) = named.monitoring.as_ref().and_then(|monitor| monitor.heartbeat.as_ref()) else { return Ok(()) };
    let Some(context) = Context::open(run, document, environment, host).await? else { return Ok(()) };
    context.exchange(&Message::ControllerHealth { enrollment, through, healthy }).await
}

pub(crate) async fn drift(run: &Run, document: &Document, environment: &Name, host: &Host, report: Report) -> Result<bool, DeploymentError> {
    let Some(context) = Context::open(run, document, environment, host).await? else { return Ok(true) };
    let rule = context.rule(DefaultAlert::Drift);
    let unread = report.unread.iter().map(|unread| unread.address.iter().map(|address| ("address".to_owned(), address.to_string())).collect()).collect::<BTreeSet<_>>();
    let drifted = Difference::coalesced(report.differences).filter(|difference| difference.fields.iter().any(Field::is_drifted)).collect::<Vec<_>>();
    let alerts = rule.iter().cartesian_product(&drifted).map(|(rule, difference)| {
        let subject = iter::once(("address".to_owned(), difference.address.to_string())).chain(difference.subject.iter().map(|subject| ("subject".to_owned(), subject.clone()))).collect();
        Ok(Alert { rule: rule.clone(), subject, state: AlertState::Firing, severity: Severity::Warning, evidence: serde_json::to_value(difference)? })
    });
    let alerts = alerts.collect::<Result<_, serde_json::Error>>()?;
    let is_reviewed = unread.is_empty() || rule.is_none();
    context.observe("drift", report.observed_at, Evaluation { rules: rule.into_iter().collect(), alerts, coverage: Coverage::Except(unread) }).await.map(|()| is_reviewed)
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
    let rule = context.rule(DefaultAlert::DeadJob);
    let page = |alerts, coverage, awaited| Message::Observe { definition: definition.clone(), evaluation: Evaluation { rules: rule.iter().cloned().collect(), alerts, coverage }, through, awaited };
    if let Some(rule) = &rule {
        let queues = Queues { operator: &context.operator, state: &context.state };
        queues
            .observe_dead(run, const { NonZero::new(100).unwrap() }, async |database, events| {
                let letters = events
                    .iter()
                    .map(|event| {
                        let subject = BTreeMap::from([
                            ("instance".to_owned(), database.instance.to_string()),
                            ("database".to_owned(), database.name.clone()),
                            ("queue".to_owned(), event.queue.clone()),
                            ("job".to_owned(), event.id.to_string()),
                            ("finished".to_owned(), event.finished.to_string()),
                        ]);
                        let unreleased = event.released_at.is_none().then(|| (AlertIdentity { definition: definition.clone(), rule: rule.clone(), subject: subject.clone() }, event.id));
                        let evidence = serde_json::to_value(Evidence { event, database })?;
                        Ok((Alert { rule: rule.clone(), subject, state: AlertState::Firing, severity: Severity::Error, evidence }, unreleased))
                    })
                    .collect::<Result<Vec<_>, serde_json::Error>>()?;
                let (alerts, unreleased): (Vec<_>, Vec<_>) = letters.into_iter().unzip();
                let unreleased = unreleased.into_iter().flatten().collect::<BTreeMap<_, _>>();
                let message = page(alerts, Coverage::Continued, unreleased.keys().cloned().collect());
                let accepted = context.exchange::<BTreeSet<AlertIdentity>>(&message).await?;
                Ok(accepted.iter().filter_map(|identity| unreleased.get(identity).copied()).collect())
            })
            .await?;
    }
    context.exchange::<BTreeSet<AlertIdentity>>(&page(Vec::new(), Coverage::default(), Vec::new())).await.map(drop)
}

pub(crate) async fn archives(run: &Run, document: &Document, environment: &Name, host: &Host) -> Result<(), DeploymentError> {
    let Some(context) = Context::open(run, document, environment, host).await? else { return Ok(()) };
    let context = &context;
    let operator = &context.operator;
    let schedule = context.capture_schedule()?;
    let rehearsals = context.named.monitoring.as_ref().and_then(|monitor| monitor.rehearsals.as_ref());
    let backup_rule = context.rule(DefaultAlert::BackupLate).filter(|_| schedule.is_some());
    let rehearsal_rule = context.rule(DefaultAlert::RehearsalLate).zip(rehearsals);
    let records = operator.store().await?.environment(environment).partition(REHEARSALS);
    let holder = operator.host.claimant("evaluate backup age and rehearsals");
    if backup_rule.is_none() && rehearsals.is_none() {
        return context.forget_archives(&records, &holder).await;
    }
    let schedule = schedule.filter(|_| backup_rule.is_some());
    let intent = crate::definition::target::placement(document, context.named, &context.state.native())?;
    let instances = &intent.resources.instances;
    let sources = data::sources(data::declared(instances, context.named.volumes.iter().map(|volume| (&volume.id).into()))).into_keys();
    let sources = sources.filter(|data| data.covered(&context.state)).map(|data| (data.subject(&context.state), data)).collect::<BTreeMap<_, _>>();
    let claim = records.claim::<String, ArchiveHistory>(zirbana_state::Scope::everything(), &holder).await?;
    let through = Timestamp::now();
    let (Backups { archives, unread, .. }, unavailable) = match continuity::backups(run, document, environment, host, None, Versions::Current).await {
        Ok(backups) => (backups, None),
        Err(error) => (Backups::default(), Some(error)),
    };
    let by_subject = grouped::<_, _, Vec<_>>(archives.iter().map(|archive| (&archive.subject, [archive])));
    let unread_subjects = unread.iter().map(|archive| &archive.subject).collect::<BTreeSet<_>>();
    let evaluate = async {
        let (reviews, alerts) = sources
            .iter()
            .map(|(subject, source)| {
                let key = serde_json::to_string(subject)?;
                let is_complete = unavailable.is_none() && !unread_subjects.contains(subject);
                let copies = by_subject.get(subject).into_iter().flatten().copied();
                let order = |archive: &&Archive| (archive.captured, archive.id);
                let restorable = copies.clone().filter(|archive| is_complete && !matches!(archive.expiry, Expiry::At(_))).max_by_key(order);
                let scheduled = copies.filter(|archive| archive.expiry == Expiry::Scheduled);
                let latest = scheduled.clone().max_by_key(order);
                let (history, capture) = ArchiveHistory::review(claim.found().get(&key), schedule, is_complete.then_some(scheduled.map(capture)), rehearsals.is_some(), through);
                let alert = backup_rule.iter().cartesian_product(capture).map(|(rule, review)| Alert {
                    rule: rule.clone(),
                    subject: labels(source),
                    state: review.state,
                    severity: Severity::Error,
                    evidence: json!({"source": subject, "archive": latest.map(|archive| archive.id), "captured": latest.map(|archive| archive.captured), "missed": review.missed, "schedule": schedule}),
                });
                Ok(((key, Review { source, history, archive: restorable, capture }), alert.collect::<Vec<_>>()))
            })
            .collect::<Result<(BTreeMap<_, _>, Vec<_>), DeploymentError>>()?;
        claim
            .update(|draft| {
                reviews.iter().try_for_each(|(key, review)| draft.set(key.clone(), Some(review.history.clone())))?;
                claim.found().iter().filter(|(key, _)| !reviews.contains_key(*key)).try_for_each(|(key, _)| draft.set(key.clone(), None))
            })
            .await?;
        let backup = context.observe("backup", through, Evaluation { rules: backup_rule.iter().cloned().collect(), alerts: alerts.into_iter().flatten().collect(), coverage: Coverage::default() });
        let rehearsing = async {
            let Some(rehearsals) = rehearsals else { return context.observe("rehearsal", through, Evaluation::default()).await };
            let work = stream::iter(&reviews).map(async |(key, review)| {
                let updated = rehearse(context, rehearsals, review.source, review.history.rehearsal.clone(), review.archive, through).await;
                claim.set(key.clone(), Some(ArchiveHistory { rehearsal: updated.clone(), ..review.history })).await?;
                Ok::<_, DeploymentError>((review.source, updated))
            });
            let rehearsed = work.buffered(context.run.parallel.get()).collect::<Vec<_>>().await.into_iter().collect::<Result<Vec<_>, _>>()?;
            let now = Timestamp::now();
            let alerts = rehearsal_rule.iter().cartesian_product(&rehearsed).map(|((rule, policy), (source, rehearsal))| Alert {
                rule: rule.clone(),
                subject: labels(source),
                state: rehearsal.state(through, now, policy.fresh_for.into()),
                severity: Severity::Error,
                evidence: json!({"source": source.subject(&context.state), "rehearsal": rehearsal, "freshFor": policy.fresh_for}),
            });
            context.observe("rehearsal", now, Evaluation { rules: rehearsal_rule.iter().map(|(rule, _)| rule.clone()).collect(), alerts: alerts.collect(), coverage: Coverage::default() }).await
        };
        let (backup, rehearsing) = tokio::join!(backup, rehearsing);
        let reported = async {
            backup?;
            claim
                .update(|draft| {
                    reviews.into_iter().try_for_each(|(key, review)| {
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

fn capture(archive: &Archive) -> Capture {
    let started = archive.id.get_timestamp().and_then(|stamp| {
        let (seconds, nanos) = stamp.to_unix();
        Timestamp::UNIX_EPOCH.checked_add(Duration::new(seconds, nanos)).ok()
    });
    Capture { started: started.unwrap_or(archive.captured), completed: archive.captured }
}

async fn rehearse(context: &Context<'_>, schedule: &Rehearsals, source: &Data, prior: Rehearsal, archive: Option<&Archive>, through: Timestamp) -> Rehearsal {
    let Context { run, operator, named, machine, .. } = context;
    let (environment, on) = (named.id.name(), schedule.on.as_ref().unwrap_or(machine).name());
    let period: Duration = zirbana::quantities::Duration::from(schedule.every).into();
    let is_due = prior.attempted.is_none_or(|previous| through >= previous.saturating_add(period).unwrap_or(Timestamp::MAX));
    let Some(archive) = archive.filter(|_| is_due) else { return prior };
    let within = schedule.within.or(Some(schedule.every.into()));
    let run = run.renewed().unlimited().within(within);
    let selected = ArchiveId::Exact { id: archive.id, version: archive.version.clone() };
    let on = (!matches!(source, Data::Bucket { .. })).then_some(on);
    let restored = Box::pin(rehearsal::verify(&run, operator.document, environment, operator.host, &source.into(), (&selected, prior.scratch), on)).await;
    Rehearsal {
        attempted: Some(through),
        archive: Some(archive.id),
        version: archive.version.clone(),
        succeeded: restored.as_ref().ok().map(|_| Timestamp::now()).or(prior.succeeded),
        failure: restored.err().map(|error| error.to_string()),
        ..prior
    }
}
