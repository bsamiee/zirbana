use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use jiff::{SignedDuration, Timestamp, tz::TimeZone};
use opentelemetry_semantic_conventions::attribute::HOST_NAME;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana::Environment;
use zirbana::daemon::HostDuty;
use zirbana::errors::grouped;
use zirbana::machine::Machine;
use zirbana::monitoring::{DefaultAlert, Rehearsals};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::quantities;
use zirbana::reference::{Address, Id, Kind};
use zirbana_backup::{Archive, ArchiveId, Expiry, Selection, Subject, Unread};
use zirbana_jobs::postgres::DeadLetterEvent;
use zirbana_monitoring::InvalidSetting;
use zirbana_monitoring::alerts::{Alert, AlertIdentity, AlertState, Coverage, Evaluation, Severity};
use zirbana_monitoring::contact::Contact;
use zirbana_monitoring::schedules::{Capture, CaptureReview, CaptureSchedule};
use zirbana_provisioning::record::Record;

use super::roles::installed_judges;
use super::{ControllerHealth, Message, Request, enabled, exchange};
use crate::DeploymentError;
use crate::changes::comparison::{Difference, Field};
use crate::continuity::archiving::{self, ArchiveReview, REVIEWS};
use crate::continuity::data;
use crate::continuity::{self, ArchiveError, Backups, Selector, recoverability, rehearsal};
use crate::errors::both;
use crate::host::{Host, Run};
use crate::machines::daemons::service_prefix;
use crate::observation::stores::first_answer;
use crate::observation::{Contacts, contacts};
use crate::operator::Operator;
use crate::plan::drift::Report;
use crate::plan::inventory::each;
use crate::services::postgres::queues::operator::Queues;
use crate::state::Snapshot;
use crate::state::availability::Availability;
use crate::state::controllers::{Failure, UnmetDemand};
use crate::state::work::Receipt;
use crate::state::work::continuity::{Data, Database};
use crate::state::work::lifecycle::{ChangeStage, Return};

// --- [VALUES] --------------------------------------------------------------------------

const CAPTURES: &str = "monitoring-captures";
const START: Duration = Duration::from_mins(10);
const REHEARSALS: &str = "monitoring-rehearsals";
const ANSWER_TIME: quantities::Duration = quantities::Duration::from_secs(const { NonZero::new(10).unwrap() });

// --- [TYPES] ---------------------------------------------------------------------------

struct Context<'run> {
    run: &'run Run,
    operator: Operator<'run>,
    named: &'run Environment,
    judges: Vec<Id<{ Kind::Machine }>>,
    state: Snapshot,
}

// --- [ARCHIVES]

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
struct CaptureHistory {
    reviewed: Option<CaptureReview>,
    pending: Option<CaptureReview>,
}

impl CaptureHistory {
    fn review(prior: Option<&Self>, schedule: CaptureSchedule, captures: Option<impl IntoIterator<Item = Capture>>, through: Timestamp) -> (Self, CaptureReview) {
        let of_schedule = |review: Option<CaptureReview>| review.filter(|review| review.schedule == schedule);
        let is_firing = |review: &CaptureReview| review.state == AlertState::Firing;
        let reviewed = of_schedule(prior.and_then(|history| history.reviewed));
        let pending = of_schedule(prior.and_then(|history| history.pending));
        let review = pending.unwrap_or_else(|| schedule.review(reviewed, captures, through));
        let pending = Some(review).filter(is_firing).filter(|_| !reviewed.as_ref().is_some_and(is_firing));
        (Self { reviewed: reviewed.or(Some(review)), pending }, review)
    }
}

struct Archived {
    sources: BTreeMap<String, (Subject, Data)>,
    servers: BTreeMap<String, Name>,
    copies: BTreeMap<Subject, Vec<Archive>>,
    unread: Vec<Unread>,
    unavailable: Option<DeploymentError>,
}

impl Archived {
    async fn read(Context { run, operator, named, state, .. }: &Context<'_>) -> Result<Self, DeploymentError> {
        let intent = crate::definition::target::placement(operator.document, named, &state.native())?;
        let sources = data::sources(data::declared(&intent.resources.instances, named.volumes.iter().map(|volume| (&volume.id).into()))).into_keys();
        let sources = sources.filter(|data| data.covered(state)).map(|data| {
            let subject = data.subject(state);
            Ok::<_, serde_json::Error>((serde_json::to_string(&subject)?, (subject, data)))
        });
        let sources = sources.collect::<Result<_, _>>()?;
        let is_continuous = named.backup.as_ref().is_some_and(|policy| policy.continuous.is_some());
        let servers = archiving::archived(&intent.resources.instances).filter(|_| is_continuous).map(|instance| (instance.name().to_string(), instance.name().clone())).collect();
        let listed = continuity::backups(run, operator.document, named.id.name(), operator.host).await;
        let (Backups { archives, unread, .. }, unavailable) = listed.map_or_else(|error| (Backups::default(), Some(error)), |backups| (backups, None));
        Ok(Self { sources, servers, copies: grouped(archives.into_iter().map(|archive| (archive.subject.clone(), [archive]))), unread, unavailable })
    }

    fn of(&self, subject: &Subject) -> (&[Archive], bool) {
        let is_complete = self.unavailable.is_none() && self.unread.iter().all(|archive| archive.subject != *subject);
        (self.copies.get(subject).map_or_default(Vec::as_slice), is_complete)
    }

    fn has_version(&self, state: &Snapshot, subject: &Subject, source: &Data) -> bool {
        let scheduled = self.of(subject).0.iter().filter(|archive| archive.expiry == Expiry::Scheduled).max_by_key(|archive| captured(archive));
        let contents = scheduled.and_then(|archive| archive.read_description::<data::Contents>().ok());
        source.version(state).zip(contents).is_some_and(|(version, contents)| contents.holds(version))
    }

    fn failures(self) -> impl Iterator<Item = DeploymentError> { self.unavailable.into_iter().chain(self.unread.into_iter().map(|unread| ArchiveError::from(unread).into())) }
}

// --- [REHEARSALS]

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Rehearsal {
    began: Option<Timestamp>,
    attempted: Option<Timestamp>,
    archive: Option<ArchiveId>,
    #[serde(default)]
    instant: Option<Timestamp>,
    succeeded: Option<Timestamp>,
    took: Option<SignedDuration>,
    failure: Option<String>,
}

impl Rehearsal {
    const fn new() -> Self { Self { began: None, attempted: None, archive: None, instant: None, succeeded: None, took: None, failure: None } }

    fn is_due(&self, schedule: &Rehearsals, through: Timestamp) -> bool {
        let period: Duration = quantities::Duration::from(schedule.every).into();
        self.attempted.is_none_or(|previous| through >= previous.saturating_add(period).unwrap_or(Timestamp::MAX))
    }

    fn ended(self, through: Timestamp, archive: Option<ArchiveId>, outcome: Result<(Timestamp, SignedDuration), DeploymentError>) -> Self {
        let attempted = Self { attempted: Some(through), archive, ..self };
        match outcome {
            Ok((instant, took)) => Self { instant: Some(instant), succeeded: Some(Timestamp::now()), took: Some(took), failure: None, ..attempted },
            Err(error) => Self { failure: Some(std::error::Report::new(error).to_string()), ..attempted },
        }
    }

    fn state(&self, through: Timestamp, now: Timestamp, fresh_for: Duration) -> AlertState {
        let age = now.duration_since(self.succeeded.or(self.began).unwrap_or(through));
        AlertState::decided(age >= SignedDuration::try_from(fresh_for).unwrap_or(SignedDuration::MAX), self.succeeded.is_none() || age < SignedDuration::ZERO)
    }
}

fn labels(data: &Data) -> BTreeMap<String, String> {
    match Selector::from(data) {
        Selector::Database(Database { instance, name }) => BTreeMap::from([("instance".to_owned(), instance.to_string()), ("database".to_owned(), name)]),
        Selector::Resource(owner) => BTreeMap::from([("resource".to_owned(), owner.to_string())]),
    }
}

impl<'run> Context<'run> {
    async fn open(run: &'run Run, document: &'run Document, environment: &Name, host: &'run Host) -> Result<Option<Self>, DeploymentError> {
        let named = crate::definition::target::environment(document, environment)?;
        if !enabled(named) {
            return Ok(None);
        }
        let operator = Operator::connecting(run, document, Some(named), host);
        let state = run.bounded(async || operator.state().await).await?;
        let judges = installed_judges(named, &state).into_iter().cloned().collect::<Vec<_>>();
        Ok((!judges.is_empty()).then_some(Self { run, operator, named, judges, state }))
    }

    fn definition(&self, category: &str) -> String { format!("{}/{}/environment/{category}", self.operator.document.backend, self.named.id.name()) }

    fn rule(&self, default: DefaultAlert) -> Option<String> { super::rule(self.named.monitoring.as_ref().map(|monitor| &monitor.disabled), &self.named.alerts, default) }

    fn attended(&self) -> impl Iterator<Item = &Id<{ Kind::Machine }>> { self.judges.iter().filter(|judge| !self.state.is_down(judge.name())) }

    async fn records(&self, name: &str) -> Result<zirbana_state::Partition, DeploymentError> { Ok(self.operator.store().await?.environment(self.named.id.name()).child(name)) }

    async fn ask<A: serde::de::DeserializeOwned>(&self, judge: &Id<{ Kind::Machine }>, message: &Message) -> Result<A, DeploymentError> {
        self.run.renewed().bounded(async || exchange(&self.operator, self.named, &self.state, judge, message).await).await
    }

    async fn tell<A: serde::de::DeserializeOwned>(&self, request: Request) -> Result<A, DeploymentError> {
        let message = Message::from(request);
        let told = first_answer(self.attended(), async |judge| self.ask(judge, &message).await).await;
        told.map(|(_, answer)| answer).or_else(|failures| {
            DeploymentError::all(failures.into_iter().map(|(_, error)| error))?;
            Err(DeploymentError::Destination { name: self.named.id.to_string(), reason: "every machine that evaluates its alerts is lost".to_owned() })
        })
    }

    async fn observe(&self, category: &str, through: Timestamp, evaluation: Evaluation<Value>) -> Result<(), DeploymentError> {
        let request = Request::Observe { definition: self.definition(category), evaluation, through, awaited: Vec::new() };
        self.tell::<BTreeSet<AlertIdentity>>(request).await.map(drop)
    }

    async fn forget<Record: zirbana_state::Value>(&self, records: &str, category: &str) -> Result<(), DeploymentError> {
        let records = self.records(records).await?;
        if records.is_initialized().await? {
            let claim = records.claim::<String, Record>(zirbana_state::Scope::everything(), &self.operator.host.claimant("forget what no alert reads any more")).await?;
            let cleared = claim.update(|draft| claim.found().iter().try_for_each(|(key, _)| draft.set(key.clone(), None))).await;
            both(cleared.map_err(DeploymentError::from), claim.release().await.map_err(DeploymentError::from))?;
        }
        self.observe(category, Timestamp::now(), Evaluation::default()).await
    }

    fn capture_schedule(&self) -> Result<Option<CaptureSchedule>, InvalidSetting> {
        let policy = self.named.backup.as_ref().and_then(|backups| backups.schedule);
        let schedule = policy.map(|policy| {
            let period = policy.every.0;
            let weekday = TimeZone::UTC.to_datetime(Timestamp::UNIX_EPOCH).weekday().to_sunday_zero_offset();
            let sunday = Timestamp::UNIX_EPOCH - SignedDuration::from_hours(24 * i64::from(weekday));
            let anchor = sunday + period.offset(&format!("{}{}", service_prefix(&self.operator.project), HostDuty::Backup));
            CaptureSchedule::new(anchor, period.into(), policy.limit().into(), policy.keep.into())
        });
        schedule.transpose()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn controller(run: &Run, document: &Document, environment: &Name, host: &Host, health: ControllerHealth) -> Result<(), DeploymentError> {
    let run = &run.within(Some(ANSWER_TIME));
    let Some(context) = Context::open(run, document, environment, host).await? else { return Ok(()) };
    let Contacts { roster, machines, .. } = context.run.renewed().bounded(async || contacts(&context.operator, context.named).await).await?;
    let is_silent = |machine: &Id<{ Kind::Machine }>| matches!(machines.get(machine), Some(Contact::Silent { .. }));
    let silent = roster.silent(&context.state).filter(|(machine, _)| !is_silent(machine));
    let silent = silent.map(|(machine, since)| (DefaultAlert::ControllerSilent, (HOST_NAME, machine.name().to_string()), since, "its machine is in service, and its controller does not report"));
    let failing = health.failures.iter().map(|(duty, Failure { since, reason })| (DefaultAlert::DutyFailing, ("duty", duty.to_string()), *since, reason.as_str()));
    let through = health.through;
    let alerts = failing.chain(silent).filter_map(|(default, (label, subject), since, reason)| {
        let (rule, subject) = (context.rule(default)?, BTreeMap::from([(label.to_owned(), subject)]));
        Some(Alert { rule, subject, state: AlertState::Firing, severity: Severity::Error, since: Some(since), evidence: json!({ "reason": reason }) })
    });
    let unmet = health.unmet.iter().filter_map(|(process, UnmetDemand { since, copies })| {
        let (rule, subject) = (context.rule(DefaultAlert::DemandUnmet)?, BTreeMap::from([("process".to_owned(), process.to_string())]));
        Some(Alert { rule, subject, state: AlertState::Firing, severity: Severity::Warning, since: Some(*since), evidence: json!(copies) })
    });
    let alerts = alerts.chain(unmet).collect();
    let rules = [DefaultAlert::DutyFailing, DefaultAlert::ControllerSilent, DefaultAlert::DemandUnmet].into_iter().filter_map(|default| context.rule(default)).collect();
    let reached = machines.iter().filter(|(_, contact)| matches!(contact, Contact::Reachable { .. })).map(|(machine, _)| machine.name().clone()).collect::<BTreeSet<_>>();
    let evaluation = Evaluation { alerts, rules, coverage: Coverage::default() };
    let is_off = |machine: &&Machine| {
        let returned = context.state.record(&Address::from(&machine.id).operation()).and_then(Record::open).and_then(|change| match change.receipt.as_ref()? {
            Receipt::MachineChange(ChangeStage::Returning(Return { since, .. })) => Some(*since),
            _ => None,
        });
        let is_starting = || returned.is_some_and(|since| !reached.contains(machine.id.name()) && Duration::try_from(through.duration_since(since)).is_ok_and(|passed| passed < START));
        matches!(context.state.availability(machine), Availability::Off { .. }) || is_starting()
    };
    let off = context.named.machines.iter().filter(is_off).map(|machine| machine.id.name().clone()).collect();
    let message = Message::from(Request::ControllerHealth { health, reached, off });
    let telling = each(context.attended(), run.parallel, async |judge| context.ask::<()>(judge, &message).await);
    let (told, observed) = tokio::join!(telling, context.observe("controller", through, evaluation));
    let (heard, failures): (Vec<()>, Vec<_>) = told.into_iter().partition_result();
    let told = if heard.is_empty() { DeploymentError::all(failures) } else { Ok(()) };
    both(told, observed).map(drop)
}

pub(crate) async fn drift(run: &Run, document: &Document, environment: &Name, host: &Host, report: Report) -> Result<bool, DeploymentError> {
    let Some(context) = Context::open(run, document, environment, host).await? else { return Ok(true) };
    let rule = context.rule(DefaultAlert::Drift);
    let unread = report.unread.iter().map(|unread| unread.address.iter().map(|address| ("address".to_owned(), address.to_string())).collect()).collect::<BTreeSet<_>>();
    let drifted = Difference::coalesced(report.differences).filter(|difference| difference.fields.iter().any(Field::is_drifted)).collect::<Vec<_>>();
    let alerts = rule.iter().cartesian_product(&drifted).map(|(rule, difference)| {
        let subject = iter::once(("address".to_owned(), difference.address.to_string())).chain(difference.subject.iter().map(|subject| ("subject".to_owned(), subject.clone()))).collect();
        Ok(Alert { rule: rule.clone(), subject, state: AlertState::Firing, severity: Severity::Warning, since: None, evidence: serde_json::to_value(difference)? })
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
    let page = |alerts, coverage, awaited| Request::Observe { definition: definition.clone(), evaluation: Evaluation { rules: rule.iter().cloned().collect(), alerts, coverage }, through, awaited };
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
                        Ok((Alert { rule: rule.clone(), subject, state: AlertState::Firing, severity: Severity::Error, since: Some(event.finished), evidence }, unreleased))
                    })
                    .collect::<Result<Vec<_>, serde_json::Error>>()?;
                let (alerts, unreleased): (Vec<_>, Vec<_>) = letters.into_iter().unzip();
                let unreleased = unreleased.into_iter().flatten().collect::<BTreeMap<_, _>>();
                let message = page(alerts, Coverage::Continued, unreleased.keys().cloned().collect());
                let accepted = context.tell::<BTreeSet<AlertIdentity>>(message).await?;
                Ok(accepted.iter().filter_map(|identity| unreleased.get(identity).copied()).collect())
            })
            .await?;
    }
    context.tell::<BTreeSet<AlertIdentity>>(page(Vec::new(), Coverage::default(), Vec::new())).await.map(drop)
}

pub(crate) async fn backups(run: &Run, document: &Document, environment: &Name, host: &Host) -> Result<(), DeploymentError> {
    let Some(context) = Context::open(run, document, environment, host).await? else { return Ok(()) };
    let (scheduled, continuous) = tokio::join!(Box::pin(scheduled_copies(&context, host)), Box::pin(continuous_archives(&context, host)));
    let recorded = Box::pin(recoverability::review(run, document, context.named, host)).await;
    DeploymentError::all([scheduled, continuous, recorded].into_iter().filter_map(Result::err))
}

async fn continuous_archives(context: &Context<'_>, host: &Host) -> Result<(), DeploymentError> {
    let is_declared = context.named.backup.as_ref().is_some_and(|policy| policy.continuous.is_some());
    let Some(rule) = context.rule(DefaultAlert::BackupLate).filter(|_| is_declared) else { return context.forget::<ArchiveReview>(REVIEWS, "archive").await };
    let claim = context.records(REVIEWS).await?.claim::<String, ArchiveReview>(zirbana_state::Scope::everything(), &host.claimant("review continuous archives")).await?;
    let through = Timestamp::now();
    let evaluated = async {
        let prior = |instance: &Name| claim.found().get(&instance.to_string());
        let examined = archiving::examine(context.run, &context.operator, context.named, &context.state, |_| true, prior).await?;
        let subject = |instance: &Name| BTreeMap::from([("instance".to_owned(), instance.to_string())]);
        let reviewed = examined.iter().filter_map(|server| Some((&server.instance, server.reviewed(prior(&server.instance), through)?))).collect::<Vec<_>>();
        let alerts = reviewed.iter().map(|(instance, (_, problems))| Alert {
            rule: rule.clone(),
            subject: subject(instance),
            state: AlertState::decided(!problems.is_empty(), false),
            severity: Severity::Error,
            since: None,
            evidence: json!({ "server": instance, "problems": problems }),
        });
        let unread = examined.iter().filter(|server| server.archive.is_err()).map(|server| subject(&server.instance)).collect();
        context.observe("archive", through, Evaluation { rules: [rule.clone()].into(), alerts: alerts.collect(), coverage: Coverage::Except(unread) }).await?;
        claim
            .update(|draft| {
                let left = claim.found().iter().filter(|(key, _)| examined.iter().all(|server| server.instance.to_string() != **key));
                left.map(|(key, _)| key.clone()).try_for_each(|key| draft.set(key, None))?;
                reviewed.iter().try_for_each(|(instance, (review, _))| draft.set(instance.to_string(), Some(review.clone())))
            })
            .await?;
        drop(reviewed);
        DeploymentError::all(examined.into_iter().filter_map(|server| Some(server.archive.err()?.during(format!("read the continuous archive of {}", server.instance)))))
    }
    .await;
    both(evaluated, claim.release().await.map_err(DeploymentError::from)).map(drop)
}

async fn scheduled_copies(context: &Context<'_>, host: &Host) -> Result<(), DeploymentError> {
    let Some((rule, schedule)) = context.rule(DefaultAlert::BackupLate).zip(context.capture_schedule()?) else { return context.forget::<CaptureHistory>(CAPTURES, "backup").await };
    let holder = host.claimant("evaluate the age of backups");
    let claim = context.records(CAPTURES).await?.claim::<String, CaptureHistory>(zirbana_state::Scope::everything(), &holder).await?;
    let through = Timestamp::now();
    let evaluated = async {
        let archived = Archived::read(context).await?;
        let (reviews, alerts): (BTreeMap<_, _>, Vec<_>) = archived
            .sources
            .iter()
            .filter(|(_, (subject, source))| !archived.has_version(&context.state, subject, source))
            .map(|(key, (subject, source))| {
                let (copies, is_complete) = archived.of(subject);
                let scheduled = copies.iter().filter(|archive| archive.expiry == Expiry::Scheduled);
                let latest = scheduled.clone().max_by_key(|archive| captured(archive));
                let (history, review) = CaptureHistory::review(claim.found().get(key), schedule, is_complete.then(|| scheduled.map(capture)), through);
                let evidence =
                    json!({"source": subject, "archive": latest.map(|archive| archive.id), "captured": latest.map(|archive| archive.captured), "missed": review.missed, "schedule": schedule});
                let alert = Alert { rule: rule.clone(), subject: labels(source), state: review.state, severity: Severity::Error, since: None, evidence };
                ((key, (history, review)), alert)
            })
            .unzip();
        claim
            .update(|draft| {
                reviews.iter().try_for_each(|(key, (history, _))| draft.set((*key).clone(), Some(*history)))?;
                claim.found().iter().filter(|(key, _)| !reviews.contains_key(key)).try_for_each(|(key, _)| draft.set(key.clone(), None))
            })
            .await?;
        context.observe("backup", through, Evaluation { rules: [rule.clone()].into(), alerts, coverage: Coverage::default() }).await?;
        claim.update(|draft| reviews.iter().try_for_each(|(key, (_, review))| draft.set((*key).clone(), Some(CaptureHistory { reviewed: Some(*review), pending: None })))).await?;
        Ok::<_, DeploymentError>(archived)
    }
    .await;
    let released = claim.release().await.map_err(DeploymentError::from);
    both(evaluated, released).and_then(|(archived, ())| DeploymentError::all(archived.failures()))
}

pub(crate) async fn rehearsals(run: &Run, document: &Document, environment: &Name, host: &Host) -> Result<(), DeploymentError> {
    let Some(context) = Context::open(run, document, environment, host).await? else { return Ok(()) };
    let Some(policy) = context.named.monitoring.as_ref().and_then(|monitor| monitor.rehearsals.as_ref()) else { return context.forget::<Rehearsal>(REHEARSALS, "rehearsal").await };
    let rule = context.rule(DefaultAlert::RehearsalLate);
    let holder = host.claimant("rehearse backups");
    let claim = context.records(REHEARSALS).await?.claim::<String, Rehearsal>(zirbana_state::Scope::everything(), &holder).await?;
    let through = Timestamp::now();
    let evaluated = async {
        let archived = Archived::read(&context).await?;
        claim
            .update(|draft| claim.found().iter().filter(|(key, _)| !archived.sources.contains_key(*key) && !archived.servers.contains_key(*key)).try_for_each(|(key, _)| draft.set(key.clone(), None)))
            .await?;
        let work = each(&archived.sources, run.parallel, async |(key, (subject, source))| {
            let (copies, is_complete) = archived.of(subject);
            let restorable = copies.iter().filter(|archive| is_complete && !matches!(archive.expiry, Expiry::At(_))).max_by_key(|archive| captured(archive));
            let prior = claim.found().get(key).cloned().unwrap_or_else(Rehearsal::new);
            let rehearsal = rehearse(&context, policy, source, Rehearsal { began: prior.began.or(Some(through)), ..prior }, restorable, through).await;
            claim.set(key.clone(), Some(rehearsal.clone())).await?;
            Ok::<_, DeploymentError>((labels(source), json!(subject), rehearsal))
        });
        let replays = each(&archived.servers, run.parallel, async |(key, instance)| {
            let prior = claim.found().get(key).cloned().unwrap_or_else(Rehearsal::new);
            let rehearsal = replay(&context, policy, instance, Rehearsal { began: prior.began.or(Some(through)), ..prior }, through).await;
            claim.set(key.clone(), Some(rehearsal.clone())).await?;
            Ok::<_, DeploymentError>((BTreeMap::from([("instance".to_owned(), key.clone())]), json!(instance), rehearsal))
        });
        let (copies, servers) = tokio::join!(Box::pin(work), Box::pin(replays));
        let (rehearsed, now) = (DeploymentError::collected(copies.into_iter().chain(servers))?, Timestamp::now());
        let alerts = rule.iter().cartesian_product(&rehearsed).map(|(rule, (subject, source, rehearsal))| Alert {
            rule: rule.clone(),
            subject: subject.clone(),
            state: rehearsal.state(through, now, policy.fresh_for.into()),
            severity: Severity::Error,
            since: None,
            evidence: json!({"source": source, "rehearsal": rehearsal, "freshFor": policy.fresh_for}),
        });
        let evaluation = Evaluation { alerts: alerts.collect(), rules: rule.iter().cloned().collect(), coverage: Coverage::default() };
        context.observe("rehearsal", now, evaluation).await?;
        Ok::<_, DeploymentError>(archived)
    }
    .await;
    let released = claim.release().await.map_err(DeploymentError::from);
    both(evaluated, released).and_then(|(archived, ())| DeploymentError::all(archived.failures()))
}

const fn captured(archive: &Archive) -> (Timestamp, Uuid) { (archive.captured, archive.id) }

fn capture(archive: &Archive) -> Capture {
    let started = archive.id.get_timestamp().and_then(|stamp| {
        let (seconds, nanos) = stamp.to_unix();
        Timestamp::UNIX_EPOCH.checked_add(Duration::new(seconds, nanos)).ok()
    });
    Capture { started: started.unwrap_or(archive.captured), completed: archive.captured }
}

async fn rehearse(context: &Context<'_>, schedule: &Rehearsals, source: &Data, prior: Rehearsal, archive: Option<&Archive>, through: Timestamp) -> Rehearsal {
    let Context { run, operator, named, .. } = context;
    let (environment, on) = (named.id.name(), schedule.on.as_ref().or_else(|| context.attended().next()).map(Id::name));
    let Some(archive) = archive.filter(|_| prior.is_due(schedule, through)) else { return prior };
    let run = run.renewed().unlimited().within(schedule.within.or(Some(schedule.every.into())));
    let archive = ArchiveId::from(archive);
    let on = on.filter(|_| !matches!(source, Data::Bucket { .. }));
    let rehearsed = Box::pin(rehearsal::verify(&run, operator.document, environment, operator.host, &source.into(), &Selection::Exact(archive.clone()), on)).await;
    prior.ended(through, Some(archive), rehearsed.map(|report| (report.trial.instant, report.trial.took)))
}

async fn replay(context: &Context<'_>, schedule: &Rehearsals, instance: &Name, prior: Rehearsal, through: Timestamp) -> Rehearsal {
    if !prior.is_due(schedule, through) {
        return prior;
    }
    let Context { run, operator, named, .. } = context;
    let run = run.renewed().unlimited().within(schedule.within.or(Some(schedule.every.into())));
    let replayed = Box::pin(rehearsal::replay_newest(&run, operator.document, named.id.name(), operator.host, instance)).await;
    prior.ended(through, None, replayed.map(|replayed| (replayed.instant, replayed.took)))
}
