use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Itertools, chain};
use jiff::{SignedDuration, Timestamp, tz::TimeZone};
use opentelemetry_semantic_conventions::attribute::HOST_NAME;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use zirbana::daemon::HostDuty;
use zirbana::errors::grouped;
use zirbana::machine::Machine;
use zirbana::monitoring::{DefaultAlert, Rehearsals};
use zirbana::names::Name;
use zirbana::quantities;
use zirbana::reference::{Id, Kind};
use zirbana_backup::{Archive, ArchiveId, Expiry, Listing, Selection};
use zirbana_monitoring::InvalidSetting;
use zirbana_monitoring::alerts::{Alert, AlertIdentity, AlertState, Coverage, Evaluation};
use zirbana_monitoring::contact::Contact;
use zirbana_monitoring::schedules::{Capture, CaptureReview, CaptureSchedule};
use zirbana_placement::scheduling::Unmet;
use zirbana_state::{Claim, Scope, Value};

use super::{ControllerHealth, Message, Request, enabled, evaluation, raised};
use crate::DeploymentError;
use crate::changes::comparison::Field;
use crate::continuity::archiving::{self, ArchiveReview, REVIEWS};
use crate::continuity::{ArchiveError, data};
use crate::errors::both;
use crate::host::{each, first_success};
use crate::machines::daemons::UnitName;
use crate::observation::Contacts;
use crate::operator::Operator;
use crate::plan::drift;
use crate::services::postgres::queues::operator::Queues;
use crate::state::Snapshot;
use crate::state::availability::Availability;
use crate::state::controllers::{Failure, UnmetDemand};
use crate::state::work::continuity::{Data, Database, Selector};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REVIEWS]

#[expect(unevaluated_default_field_value, reason = "Each default names no type parameter, so every instance evaluates it alike")]
struct Judgement<Record, Evidence> {
    through: Timestamp,
    subjects: BTreeMap<String, Option<(Alert<Evidence>, Record)>>,
    unread: BTreeSet<BTreeMap<String, String>> = BTreeSet::new(),
    failures: Vec<DeploymentError> = Vec::new(),
}

// --- [EVIDENCE]

#[derive(Serialize)]
#[serde(untagged)]
enum ControllerProblem<'health> {
    Reason { reason: &'health str },
    Copies(&'health Unmet),
}

#[derive(Serialize)]
struct LastCapture {
    #[serde(flatten)]
    review: CaptureReview,
    archive: Option<ArchiveId>,
    captured: Option<Timestamp>,
}

// --- [ARCHIVES]

struct Source {
    data: Data,
    copies: Vec<Archive>,
    is_complete: bool,
}

impl Source {
    fn latest(&self, selects: impl Fn(Expiry) -> bool) -> Option<&Archive> { self.copies.iter().filter(|archive| selects(archive.expiry)).max_by_key(|archive| archive.capture_order()) }

    fn has_version(&self, state: &Snapshot) -> bool {
        let contents = self.latest(|expiry| expiry == Expiry::Scheduled).and_then(|archive| archive.read_description::<data::Contents>().ok());
        self.data.version(state).zip(contents).is_some_and(|(version, contents)| contents.version() == Some(version))
    }

    fn labels(&self) -> Vec<(&'static str, String)> {
        match Selector::from(&self.data) {
            Selector::Database(Database { instance, name }) => vec![("instance", instance.to_string()), ("database", name)],
            Selector::Resource(owner) => vec![("resource", owner.to_string())],
        }
    }
}

struct Archived {
    sources: BTreeMap<String, Source>,
    servers: BTreeSet<Name>,
    failures: Vec<DeploymentError>,
}

// --- [REHEARSALS]

enum Rehearsed {
    Copy(Source),
    Server(Name),
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Rehearsal {
    began: Option<Timestamp>,
    attempted: Option<Timestamp>,
    archive: Option<ArchiveId>,
    instant: Option<Timestamp>,
    succeeded: Option<Timestamp>,
    took: Option<SignedDuration>,
    failure: Option<String>,
}

impl Rehearsal {
    fn is_due(&self, schedule: &Rehearsals, through: Timestamp) -> bool {
        let period: Duration = quantities::Duration::from(schedule.every).into();
        self.attempted.is_none_or(|previous| through >= previous.saturating_add(period).unwrap_or(Timestamp::MAX))
    }

    fn ended(self, through: Timestamp, archive: Option<ArchiveId>, outcome: Result<(Timestamp, SignedDuration), DeploymentError>) -> Self {
        let attempted = Self { attempted: Some(through), archive, ..self };
        match outcome {
            Ok((instant, took)) => Self { instant: Some(instant), succeeded: Some(Timestamp::now()), took: Some(took), failure: None, ..attempted },
            Err(error) => Self { failure: Some(error.to_string()), ..attempted },
        }
    }

    fn state(&self, through: Timestamp, now: Timestamp, fresh_for: Duration) -> AlertState {
        let age = now.duration_since(self.succeeded.or(self.began).unwrap_or(through));
        AlertState::decided(age >= SignedDuration::try_from(fresh_for).unwrap_or(SignedDuration::MAX), self.succeeded.is_none() || age < SignedDuration::ZERO)
    }
}

// --- [REVIEWER]

struct Reviewer<'run> {
    operator: &'run Operator<'run>,
    state: Snapshot,
    defaults: BTreeSet<DefaultAlert>,
}

impl<'run> Reviewer<'run> {
    async fn open(operator: &'run Operator<'run>) -> Result<Option<Self>, DeploymentError> {
        if !enabled(operator.environment) {
            return Ok(None);
        }
        let state = operator.state().await?;
        let has_judges = !operator.monitors(&state).judges().is_empty();
        Ok(has_judges.then(|| Self { operator, state, defaults: operator.environment.default_alerts() }))
    }

    // --- [MONITORS]

    fn judges(&self) -> Vec<Id<{ Kind::Machine }>> { self.operator.monitors(&self.state).judges().into_iter().filter(|judge| !self.state.target(judge.name()).is_down()).cloned().collect() }

    fn definition(&self, category: &str) -> String { format!("{}/{}/environment/{category}", self.operator.document.backend, self.operator.name()) }

    async fn ask<Answer: DeserializeOwned>(&self, judge: &Id<{ Kind::Machine }>, message: &Message) -> Result<Answer, DeploymentError> {
        self.operator.run.renewed().bounded(async || self.operator.monitors(&self.state).ask(judge, message).await).await
    }

    async fn observe<Evidence: Serialize>(
        &self,
        category: &str,
        through: Timestamp,
        evaluation: &Evaluation<Evidence>,
        awaited: Vec<AlertIdentity>,
    ) -> Result<BTreeSet<AlertIdentity>, DeploymentError> {
        let message = Message::from(Request::Observe { definition: self.definition(category), evaluation: evaluation.encode()?, through, awaited });
        let lost = || DeploymentError::refused(&self.operator.environment.id, "every machine that evaluates its alerts is lost");
        first_success(&self.judges(), async |judge| self.ask(judge, &message).await).await?.ok_or_else(lost)
    }

    // --- [RECORDS]

    async fn keep<Policy, Record: Value, Evidence: Serialize>(
        &self,
        category: &str,
        rule: DefaultAlert,
        policy: Option<Policy>,
        judge: impl AsyncFnOnce(Policy, &Claim<String, Record>) -> Result<Judgement<Record, Evidence>, DeploymentError>,
    ) -> Result<(), DeploymentError> {
        let records = self.operator.partition().await?.child(category);
        if policy.is_none() && records.location().await?.is_none() {
            return self.observe(category, Timestamp::now(), &Evaluation::<()>::default(), Vec::new()).await.map(drop);
        }
        let holder = self.operator.host.claimant(format_args!("review {category}"));
        let reviewing = records.claim::<String, Record>(Scope::everything(), &holder).during(async |claim| {
            let rule = policy.as_ref().map(|_| rule);
            let Judgement { through, subjects, unread, failures } = match policy {
                Some(policy) => judge(policy, claim).await?,
                None => Judgement { through: Timestamp::now(), subjects: BTreeMap::new(), .. },
            };
            let known = subjects.keys().cloned().collect::<BTreeSet<_>>();
            let (alerts, reviewed): (Vec<_>, Vec<_>) = subjects.into_iter().filter_map(|(key, judged)| judged.map(|(alert, record)| (alert, (key, Some(record))))).unzip();
            self.observe(category, through, &evaluation(&self.defaults, rule, alerts, Coverage::Except(unread)), Vec::new()).await?;
            let recording = claim.update(|records| {
                records.retain(|key, _| known.contains(key));
                reviewed.into_iter().for_each(|(key, record)| records.set(key, record));
            });
            recording.await?;
            DeploymentError::all(failures)
        });
        reviewing.await
    }

    async fn archives(&self) -> Result<Archived, DeploymentError> {
        let Self { operator, state, .. } = self;
        let instances = state.intent(operator)?.resources.instances;
        let (Listing { archives, unread }, unavailable) = operator.current_backups().await.map_or_else(|error| (Listing::default(), Some(error)), |listing| (listing, None));
        let mut copies = grouped::<_, _, Vec<_>>(archives.into_iter().map(|archive| (archive.subject.clone(), [archive])));
        let declared = data::declared(&instances, operator.environment.volumes.iter().map(|volume| (&volume.id).into())).map(|declared| declared.data).collect::<BTreeSet<_>>();
        let sources = declared.into_iter().filter(|data| data.covered(state)).map(|data| {
            let subject = data.subject(state);
            let is_complete = unavailable.is_none() && unread.iter().all(|archive| archive.subject != subject);
            let copies = copies.remove(&subject).unwrap_or_default();
            Ok::<_, serde_json::Error>((serde_json::to_string(&subject)?, Source { data, copies, is_complete }))
        });
        let sources = sources.collect::<Result<_, _>>()?;
        let is_continuous = operator.environment.backup.as_ref().is_some_and(|policy| policy.continuous.is_some());
        let servers = archiving::archived(&instances).filter(|_| is_continuous).map(|instance| instance.name().clone()).collect();
        Ok(Archived { sources, servers, failures: chain!(unavailable, unread.into_iter().map(|unread| ArchiveError::from(unread).into())).collect() })
    }

    // --- [BACKUPS]

    fn capture_schedule(&self) -> Result<Option<CaptureSchedule>, InvalidSetting> {
        let policy = self.operator.environment.backup.as_ref().and_then(|backups| backups.schedule);
        let schedule = policy.map(|policy| {
            let period = policy.every.0;
            let weekday = TimeZone::UTC.to_datetime(Timestamp::UNIX_EPOCH).weekday().to_sunday_zero_offset();
            let sunday = Timestamp::UNIX_EPOCH - SignedDuration::from_hours(24 * i64::from(weekday));
            let anchor = sunday + period.offset(&UnitName::from(HostDuty::Backup).service_name(&self.operator.project));
            CaptureSchedule::new(anchor, period.into(), policy.limit().into(), policy.keep.into())
        });
        schedule.transpose()
    }

    async fn scheduled_copies(&self) -> Result<(), DeploymentError> {
        let schedule = self.capture_schedule()?.filter(|_| self.defaults.contains(&DefaultAlert::BackupLate));
        let judging = self.keep("monitoring-captures", DefaultAlert::BackupLate, schedule, async |schedule, claim: &Claim<String, CaptureReview>| {
            let (through, Archived { sources, failures, .. }) = (Timestamp::now(), self.archives().await?);
            let subjects = sources.into_iter().filter(|(_, source)| !source.has_version(&self.state)).map(|(key, source)| {
                let scheduled = source.copies.iter().filter(|archive| archive.expiry == Expiry::Scheduled);
                let captures = source.is_complete.then(|| scheduled.map(|archive| Capture { started: archive.started(), completed: archive.captured }));
                let review = schedule.review(claim.found().get(&key).copied(), captures, through);
                let latest = source.latest(|expiry| expiry == Expiry::Scheduled);
                let evidence = LastCapture { review, archive: latest.map(|archive| archive.id.clone()), captured: latest.map(|archive| archive.captured) };
                (key, Some((raised(DefaultAlert::BackupLate, source.labels(), review.state, evidence), review)))
            });
            Ok(Judgement { through, subjects: subjects.collect(), failures, .. })
        });
        judging.await
    }

    async fn continuous_archives(&self) -> Result<(), DeploymentError> {
        let continuous = self.operator.environment.backup.as_ref().and_then(|policy| policy.continuous.as_ref()).filter(|_| self.defaults.contains(&DefaultAlert::BackupLate));
        let judging = self.keep(REVIEWS, DefaultAlert::BackupLate, continuous, async |_, claim: &Claim<String, ArchiveReview>| {
            let (through, prior) = (Timestamp::now(), |instance: &Name| claim.found().get(&instance.to_string()));
            let examined = self.operator.examine_archives(&self.state, |_| true, prior).await?;
            let subjects = examined.iter().map(|examined| {
                let server = examined.instance.to_string();
                let judged = examined.reviewed(prior(&examined.instance), through).map(|(review, problems)| {
                    let state = AlertState::from(!problems.is_empty());
                    (raised(DefaultAlert::BackupLate, [("instance", server.clone())], state, problems), review)
                });
                (server, judged)
            });
            let subjects = subjects.collect();
            let unread = examined.iter().filter(|server| server.archive.is_err()).map(|server| BTreeMap::from([("instance".to_owned(), server.instance.to_string())])).collect();
            let failures = examined.into_iter().filter_map(|server| server.archive.err()).collect();
            Ok(Judgement { through, subjects, unread, failures })
        });
        judging.await
    }

    async fn rehearse(&self, policy: &Rehearsals, subject: &Rehearsed, prior: Rehearsal, through: Timestamp) -> Rehearsal {
        let run = self.operator.run.renewed().unlimited().within(policy.within.or(Some(policy.every.into())));
        let operator = self.operator.with_run(&run);
        match subject {
            Rehearsed::Copy(source) => {
                let restorable = source.latest(|expiry| source.is_complete && !matches!(expiry, Expiry::At(_)));
                let Some(archive) = restorable.map(|archive| archive.id.clone()) else { return prior };
                let on = policy.on.clone().or_else(|| self.judges().into_iter().next()).filter(|_| !matches!(source.data, Data::Bucket { .. }));
                let rehearsed = Box::pin(operator.rehearse(&(&source.data).into(), &Selection::Exact(archive.clone()), on.as_ref().map(Id::name))).await;
                prior.ended(through, Some(archive), rehearsed.map(|report| (report.trial.instant, report.trial.took)))
            }
            Rehearsed::Server(instance) => {
                let replayed = Box::pin(operator.rehearse_server(instance)).await;
                prior.ended(through, None, replayed.map(|replayed| (replayed.instant, replayed.took)))
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Operator<'_> {
    pub(crate) async fn review_controllers(&self, health: ControllerHealth) -> Result<(), DeploymentError> {
        const ANSWER_TIME: quantities::Duration = quantities::Duration::from_secs(const { NonZero::new(10).unwrap() });
        const START: Duration = Duration::from_mins(10);
        let run = self.run.within(Some(ANSWER_TIME));
        let operator = self.with_run(&run);
        let Some(reviewer) = Reviewer::open(&operator).await? else { return Ok(()) };
        let state = &reviewer.state;
        let Contacts { roster, machines, .. } = run.renewed().bounded(async || operator.contacts().await).await?;

        // --- [ALERTS]

        let firing = |rule, subject, since, evidence| Alert { since: Some(since), ..raised(rule, [subject], AlertState::Firing, evidence) };
        let failing = health.failures.iter().map(|(duty, Failure { since, reason })| firing(DefaultAlert::DutyFailing, ("duty", duty.to_string()), *since, ControllerProblem::Reason { reason }));
        let is_silent = |machine: &Id<{ Kind::Machine }>| matches!(machines.get(machine), Some(Contact::Silent { .. }));
        let silent = roster.silent(state).filter(|(machine, _)| !is_silent(machine)).map(|(machine, since)| {
            let reason = "its machine is in service, and its controller does not report";
            firing(DefaultAlert::ControllerSilent, (HOST_NAME, machine.name().to_string()), since, ControllerProblem::Reason { reason })
        });
        let unmet = health.unmet.iter().map(|(process, UnmetDemand { since, copies })| firing(DefaultAlert::DemandUnmet, ("process", process.to_string()), *since, ControllerProblem::Copies(copies)));
        let rules = [DefaultAlert::DutyFailing, DefaultAlert::ControllerSilent, DefaultAlert::DemandUnmet];
        let (through, evaluation) = (health.through, evaluation(&reviewer.defaults, rules, chain!(failing, silent, unmet), Coverage::default()).encode()?);

        // --- [MACHINES]

        let reached = machines.iter().filter(|(_, contact)| matches!(contact, Contact::Reachable { .. })).map(|(machine, _)| machine.name().clone()).collect::<BTreeSet<_>>();
        let is_off = |machine: &&Machine| {
            let is_recent = |since| Duration::try_from(through.duration_since(since)).is_ok_and(|passed| passed < START);
            let target = state.target(*machine);
            matches!(target.availability, Availability::Off { .. }) || !reached.contains(machine.id.name()) && target.returning_since().is_some_and(is_recent)
        };
        let off = operator.environment.machines.iter().filter(is_off).map(|machine| machine.id.name().clone()).collect();

        // --- [MONITORS]

        let (judges, message) = (reviewer.judges(), Message::from(Request::ControllerHealth { health, reached, off }));
        let telling = each(&judges, run.parallel, async |judge| reviewer.ask::<()>(judge, &message).await);
        let (told, observed) = tokio::join!(telling, reviewer.observe("controller", through, &evaluation, Vec::new()));
        let (heard, failures): (Vec<()>, Vec<_>) = told.into_iter().partition_result();
        both(if heard.is_empty() { DeploymentError::all(failures) } else { Ok(()) }, observed).map(drop)
    }

    pub(crate) async fn review_drift(&self, report: drift::Report) -> Result<bool, DeploymentError> {
        let Some(reviewer) = Reviewer::open(self).await? else { return Ok(true) };
        let unread = report.unread.iter().map(|unread| unread.address.iter().map(|address| ("address".to_owned(), address.to_string())).collect()).collect::<BTreeSet<_>>();
        let drifted = report.subjects().filter(|(.., fields)| fields.iter().any(Field::is_drifted)).map(|(address, subject, fields)| {
            let labels = iter::once(("address", address.to_string())).chain(subject.map(|subject| ("subject", subject.to_owned())));
            raised(DefaultAlert::Drift, labels, AlertState::Firing, fields)
        });
        let is_reviewed = unread.is_empty() || !reviewer.defaults.contains(&DefaultAlert::Drift);
        reviewer.observe("drift", report.observed_at, &evaluation(&reviewer.defaults, [DefaultAlert::Drift], drifted, Coverage::Except(unread)), Vec::new()).await.map(|_| is_reviewed)
    }

    pub(crate) async fn review_dead_letters(&self) -> Result<(), DeploymentError> {
        const QUEUE: &str = "queue";
        let Some(reviewer) = Reviewer::open(self).await? else { return Ok(()) };
        let through = Timestamp::now();
        if reviewer.defaults.contains(&DefaultAlert::DeadJob) {
            let queues = Queues { context: self, state: &reviewer.state };
            queues
                .observe_dead(const { NonZero::new(100).unwrap() }, async |database, events| {
                    let alerts = events.iter().map(|event| {
                        let (instance, job, finished) = (database.instance.to_string(), event.id.to_string(), event.finished.to_string());
                        let subject = [("instance", instance), ("database", database.name.clone()), (QUEUE, event.queue.clone()), ("job", job), ("finished", finished)];
                        Alert { since: Some(event.finished), ..raised(DefaultAlert::DeadJob, subject, AlertState::Firing, event) }
                    });
                    let evaluation = evaluation(&reviewer.defaults, [DefaultAlert::DeadJob], alerts, Coverage::Continued);
                    let unreleased = events
                        .iter()
                        .zip(&evaluation.alerts)
                        .filter(|(event, _)| event.released_at.is_none())
                        .map(|(event, alert)| (AlertIdentity { definition: reviewer.definition(QUEUE), rule: alert.rule.clone(), subject: alert.subject.clone() }, event.id));
                    let unreleased = unreleased.collect::<BTreeMap<_, _>>();
                    let accepted = reviewer.observe(QUEUE, through, &evaluation, unreleased.keys().cloned().collect()).await?;
                    Ok(accepted.iter().filter_map(|identity| unreleased.get(identity).copied()).collect())
                })
                .await?;
        }
        reviewer.observe(QUEUE, through, &evaluation::<()>(&reviewer.defaults, [DefaultAlert::DeadJob], [], Coverage::default()), Vec::new()).await.map(drop)
    }

    pub(crate) async fn review_backups(&self) -> Result<(), DeploymentError> {
        let Some(reviewer) = Reviewer::open(self).await? else { return Ok(()) };
        let (scheduled, continuous) = tokio::join!(Box::pin(reviewer.scheduled_copies()), Box::pin(reviewer.continuous_archives()));
        let recorded = Box::pin(self.record_recoverability()).await;
        DeploymentError::collected([scheduled, continuous, recorded])
    }

    pub(crate) async fn review_rehearsals(&self) -> Result<(), DeploymentError> {
        let Some(reviewer) = Reviewer::open(self).await? else { return Ok(()) };
        let policy = self.environment.monitoring.as_ref().and_then(|monitoring| monitoring.rehearsals.as_ref());
        let judging = reviewer.keep("monitoring-rehearsals", DefaultAlert::RehearsalLate, policy, async |policy, claim: &Claim<String, Rehearsal>| {
            let (through, Archived { sources, servers, failures }) = (Timestamp::now(), reviewer.archives().await?);
            let copies = sources.into_iter().map(|(key, source)| (key, source.labels(), Rehearsed::Copy(source)));
            let servers = servers.into_iter().map(|server| (server.to_string(), vec![("instance", server.to_string())], Rehearsed::Server(server)));
            let rehearsed = each(copies.chain(servers), self.run.parallel, async |(key, labels, source)| {
                let prior = claim.found().get(&key).cloned().unwrap_or_default();
                let prior = Rehearsal { began: prior.began.or(Some(through)), ..prior };
                let rehearsal = if prior.is_due(policy, through) { reviewer.rehearse(policy, &source, prior, through).await } else { prior };
                claim.set(key.clone(), Some(rehearsal.clone())).await?;
                Ok::<_, DeploymentError>((key, labels, rehearsal))
            });
            let (rehearsed, now) = (DeploymentError::collected::<_, Vec<_>>(rehearsed.await)?, Timestamp::now());
            let subjects = rehearsed.into_iter().map(|(key, labels, rehearsal)| {
                let state = rehearsal.state(through, now, policy.fresh_for.into());
                (key, Some((raised(DefaultAlert::RehearsalLate, labels, state, rehearsal.clone()), rehearsal)))
            });
            Ok(Judgement { through: now, subjects: subjects.collect(), failures, .. })
        });
        judging.await
    }
}
