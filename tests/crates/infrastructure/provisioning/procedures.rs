use core::sync::atomic::{AtomicBool, Ordering};
use core::{assert_matches, num::NonZero, pin::pin, time::Duration};
use std::error::Report;
use std::sync::{Arc, nonpoison::Mutex};

use futures::{FutureExt, future::OptionFuture};
use jiff::Timestamp;
use proptest::{prelude::prop_assert_eq, property_test};
use rstest::rstest;
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, sleep};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zirbana_accounts::{Idempotency, ObjectReference, Observation, Owner, Provider, Refusal, Supplier};
use zirbana_faults::{Failpoint, Fault, Pause, Schedule, SweepError, Unreached, block_on_paused, sweep};
use zirbana_provisioning::errors::{self, ChangeError, Failure, Pending, StepError};
use zirbana_provisioning::execution::{Run, Step, Unfinished};
use zirbana_provisioning::graph::{Action, Change, Graph};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::procedure::{Cause, Next, Undo, Until};
use zirbana_provisioning::record::{Awaited, Record, Request};
use zirbana_provisioning::resources::Resources;
use zirbana_state::{Partition, Scope};
use zirbana_state_tests::{Memory, holder, over};

use crate::servers::{Server, Servers, Update};
use crate::{TestError, TestResources, change, claim_state};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PROCEDURE]

#[derive(Debug, Clone, PartialEq, Eq)]
struct Replacements;

impl Resources for Replacements {
    type Address = String;
    type Work = Replacement;
    type Receipt = Stage;
    type Outputs = Option<ObjectReference>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Replacement {
    size: u32 = 2,
    offers: usize = 2,
    needs_approval: bool = false,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, strum::EnumDiscriminants)]
#[strum_discriminants(name(Command))]
enum Stage {
    Ordering { offer: usize },
    Reviewing { server: ObjectReference, is_approved: bool },
    Stopping { server: ObjectReference },
    Switching { server: ObjectReference },
    Removing { server: ObjectReference },
    Restoring { server: Option<ObjectReference>, reason: String },
}

impl Stage {
    const fn server(&self) -> Option<&ObjectReference> {
        match self {
            Self::Ordering { .. } => None,
            Self::Reviewing { server, .. } | Self::Stopping { server } | Self::Switching { server } | Self::Removing { server } => Some(server),
            Self::Restoring { server, .. } => server.as_ref(),
        }
    }

    fn undo(self, cause: Cause<'_, TestError>) -> Undo<Self> {
        let reason = match cause {
            Cause::Failed(failure) => Report::new(failure).to_string(),
            Cause::Withdrawn(withdrawal) => withdrawal.to_string(),
        };
        match self {
            Self::Ordering { .. } => Undo::Stage(Self::Restoring { server: None, reason }),
            Self::Reviewing { server, .. } | Self::Stopping { server } => Undo::Stage(Self::Restoring { server: Some(server), reason }),
            Self::Switching { .. } | Self::Removing { .. } => Undo::Irreversible,
            Self::Restoring { .. } => Undo::Stage(self),
        }
    }
}

impl Command {
    const fn leads_to(self, next: Self) -> bool {
        matches!(
            (self, next),
            (Self::Ordering, Self::Ordering | Self::Reviewing | Self::Restoring)
                | (Self::Reviewing, Self::Reviewing | Self::Stopping | Self::Restoring)
                | (Self::Stopping, Self::Stopping | Self::Switching | Self::Restoring)
                | (Self::Switching, Self::Switching | Self::Removing)
                | (Self::Removing, Self::Removing)
                | (Self::Restoring, Self::Restoring | Self::Ordering)
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum Resize {
    Draining,
    Ordering,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Purchase;

// --- [INTERRUPTIONS]

#[derive(Debug, Clone, Copy)]
enum Signal {
    Stop,
    Drain,
    TakeOver,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ending {
    Replaced,
    Restored,
    Open,
}

#[derive(Default)]
struct Policy {
    stop: CancellationToken,
    drain: CancellationToken,
    patience: Option<Duration>,
    settles: bool,
}

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [SITE]

#[derive(Clone)]
struct Site {
    servers: Servers,
    route: Arc<Mutex<String>>,
    former: ObjectReference,
    is_route_locked: Arc<AtomicBool>,
    commands: Arc<Mutex<Vec<Command>>>,
    opened: Instant,
    healthy_after: Duration,
    interval: Duration,
    check: Duration,
    point: Arc<Failpoint>,
}

impl Site {
    fn new(servers: Servers) -> Self {
        let former = servers.insert(Server::new(1), Some(Owner::Request(Uuid::from_u128(7))));
        Self {
            servers,
            route: Arc::new(Mutex::new(former.identity.id.clone())),
            former,
            is_route_locked: Arc::default(),
            commands: Arc::default(),
            opened: Instant::now(),
            healthy_after: Duration::ZERO,
            interval: Duration::from_secs(10),
            check: Duration::ZERO,
            point: Failpoint::off(),
        }
    }

    fn without_capacity() -> Self {
        Self::new(Servers::new(Idempotency::Name).with_update(|server, update| if matches!(update, Update::Resize(_)) { Err(Refusal::State("no capacity")) } else { Ok(server.updated(update)) }))
    }

    fn behind(&self, point: &Arc<Failpoint>) -> Self { Self { servers: self.servers.behind(point), point: Arc::clone(point), ..self.clone() } }

    fn unhealthy_for(&self) -> Duration { self.healthy_after.saturating_sub(self.opened.elapsed()) }

    async fn checked(&self) -> Duration {
        OptionFuture::from((!self.check.is_zero()).then(|| sleep(self.check))).await;
        self.unhealthy_for()
    }

    async fn switch(&self, server: &ObjectReference) -> Result<(), TestError> {
        let switching = async {
            (!self.is_route_locked.load(Ordering::Relaxed)).ok_or(TestError::Fixture)?;
            self.route.lock().clone_from(&server.identity.id);
            Ok::<_, TestError>(())
        };
        self.point.call(switching, || TestError::Fixture).await
    }

    fn observed(&self) -> (Vec<Server>, Option<Server>) {
        let (servers, route) = (self.servers.objects(), self.route.lock().clone());
        let serving = servers.iter().find(|found| found.identity.id == route).map(|found| found.observed);
        (servers.into_iter().map(|found| found.observed).collect(), serving)
    }

    fn unrecorded(&self, record: &Record<Replacements>) -> Vec<Observation<Server>> {
        let stage = record.stage::<Stage>();
        let known = [stage.as_ref().and_then(Stage::server), record.outputs().and_then(|outputs| outputs.values.as_ref()), Some(&self.former)];
        let is_recorded = |found: &Observation<Server>| {
            known.into_iter().flatten().any(|server| server.identity == found.identity) || record.live().any(|request| request.claims_supplier(Provider::Digitalocean, None, found))
        };
        self.servers.objects().into_iter().filter(|found| !is_recorded(found)).collect()
    }
}

fn replaced(size: u32) -> (Vec<Server>, Option<Server>) { (vec![Server::new(size)], Some(Server::new(size))) }

fn restored() -> (Vec<Server>, Option<Server>) { replaced(1) }

// --- [RUNS]

async fn replace(step: &mut Step<'_, Replacements, TestError>, site: &Site) -> Result<Outputs<Replacements>, TestError> {
    let (servers, work) = (&site.servers, step.change.work);
    let former = step.current().and_then(|outputs| outputs.values.clone()).unwrap_or_else(|| site.former.clone());
    let replacing = step.proceed(
        Stage::Ordering { offer: 1 },
        async |step, stage| {
            site.commands.lock().push(Command::from(&stage));
            match stage {
                Stage::Ordering { offer } => match step.create(servers, 1).await {
                    Err(Failure::Change(ChangeError { fault: errors::Fault::Rejected(_), .. })) if offer < work.offers => Ok(Next::Stage(Stage::Ordering { offer: offer + 1 })),
                    created => {
                        let (server, _) = created?;
                        for update in [Update::Stop, Update::Resize(work.size), Update::Start] {
                            step.change(servers, &server, update, None).await?;
                        }
                        let reviewing = Stage::Reviewing { server, is_approved: false };
                        Ok(match site.unhealthy_for() {
                            Duration::ZERO => Next::Stage(reviewing),
                            _ => Next::Wait { stage: reviewing, until: Until::After(site.interval), reason: "a healthy answer".to_owned() },
                        })
                    }
                },
                Stage::Reviewing { server, is_approved } => match (is_approved || !work.needs_approval, step.bounded(site.checked()).await?) {
                    (false, _) => Ok(Next::Wait { stage: Stage::Reviewing { server, is_approved }, until: Until::Action, reason: "an approval".to_owned() }),
                    (true, Duration::ZERO) => Ok(Next::Stage(Stage::Stopping { server })),
                    (true, _) => Ok(Next::Wait { stage: Stage::Reviewing { server, is_approved }, until: Until::After(site.interval), reason: "a healthy answer".to_owned() }),
                },
                Stage::Stopping { server } => {
                    step.change(servers, &former, Update::Stop, None).await?;
                    Ok(Next::Stage(Stage::Switching { server }))
                }
                Stage::Switching { server } => {
                    step.admit().await?;
                    site.switch(&server).await?;
                    Ok(Next::Stage(Stage::Removing { server }))
                }
                Stage::Removing { server } => {
                    step.remove(servers, &former).await?;
                    remove_abandoned(step, servers).await?;
                    Ok(Next::Complete(server))
                }
                Stage::Restoring { server, reason } => {
                    step.change(servers, &former, Update::Start, None).await?;
                    if let Some(server) = &server {
                        step.remove(servers, server).await?;
                    }
                    remove_abandoned(step, servers).await?;
                    Ok(Next::Undone { reason })
                }
            }
        },
        Stage::undo,
    );
    replacing.await.map(Outputs::new)
}

async fn remove_abandoned(step: &mut Step<'_, Replacements, TestError>, servers: &Servers) -> Result<(), TestError> {
    let supplier: &dyn Supplier<Server> = servers;
    for (owner, found) in step.abandoned(servers).await? {
        let left = supplier.record(&found, Some(owner)).await.map_err(Failure::Effect)?;
        step.remove(servers, &left).await?;
    }
    Ok(())
}

fn replacement(work: Replacement) -> Change<Replacements> { change("shop".to_owned(), Action::Run, work) }

async fn perform(environment: &Partition, site: &Site, change: &Change<Replacements>, policy: &Policy) -> Result<Option<Unfinished<String, TestError>>, TestError> {
    let claim = environment.claim::<String, Record<Replacements>>(Scope::everything(), &holder("ann")).await?;
    let run = Run { limit: NonZero::<usize>::MIN, stop: policy.stop.clone(), drain: Some(policy.drain.clone()), patience: policy.patience, records: Some(&claim), settles: policy.settles, .. };
    let execution = Graph::new([change.clone()], claim.state().iter())?.execute(&run, async |step| replace(step, site).await).await;
    claim.release().await?;
    Ok(execution.unfinished.into_values().next())
}

async fn cut(fault: Fault, environment: &Partition, site: &Site, change: &Change<Replacements>) -> Result<(), TestError> {
    let point = fault.at(1);
    let ended = point.run(perform(environment, &Site { servers: site.servers.behind(&point), ..site.clone() }, change, &Policy::default())).await;
    sleep(environment.lease * 2).await;
    ended.is_none().ok_or(TestError::Fixture)
}

async fn finish(environment: &Partition, site: &Site, change: &Change<Replacements>) -> Result<Option<Unfinished<String, TestError>>, TestError> {
    match perform(environment, site, change, &Policy::default()).await? {
        Some(Unfinished::Failed(TestError::Supplier(Failure::Change(ChangeError { request: Some(request), fault: errors::Fault::Unresolved(_), .. })))) => {
            decide(environment, |record| record.abandon(request, "the supplier shows no server of it".to_owned())).await?;
            perform(environment, site, change, &Policy::default()).await
        }
        ended => Ok(ended),
    }
}

async fn decide(environment: &Partition, decision: impl FnOnce(&mut Record<Replacements>) -> Result<(), errors::Fault>) -> Result<(), TestError> {
    let (claim, address) = (environment.claim::<String, Record<Replacements>>(Scope::everything(), &holder("eve")).await?, "shop".to_owned());
    let mut record = claim.state().get(&address).cloned().unwrap_or_default();
    let decided = decision(&mut record).map_err(|fault| ChangeError { address: address.clone(), request: None, fault });
    if decided.is_ok() {
        claim.set(address, Some(record)).await?;
    }
    claim.release().await?;
    Ok(decided?)
}

async fn recorded(environment: &Partition) -> Result<Record<Replacements>, TestError> {
    Ok(environment.inspect::<String, Record<Replacements>>().await?.state.get(&"shop".to_owned()).cloned().unwrap_or_default())
}

// --- [EXPECTATIONS]

fn is_without_capacity(failure: &TestError) -> bool { matches!(failure, TestError::Supplier(Failure::Effect(error)) if error.refusal() == Some(Refusal::State("no capacity"))) }

fn is_withdrawn(ended: Option<&Unfinished<String, TestError>>, expected: &str) -> bool {
    matches!(ended, Some(Unfinished::Failed(TestError::Change(ChangeError { fault: errors::Fault::Rejected(reason), .. }))) if reason == expected)
}

#[track_caller]
fn assert_settled(site: &Site, record: &Record<Replacements>, expected: &(Vec<Server>, Option<Server>), context: &str) {
    assert_eq!((&site.observed(), record.open(), record.abandoned.as_slice()), (expected, None, [].as_slice()), "{context}");
    let commands = site.commands.lock().clone();
    let skipped = commands.array_windows::<2>().filter(|[earlier, later]| !earlier.leads_to(*later)).collect::<Vec<_>>();
    assert_eq!((commands.first(), skipped), (Some(&Command::Ordering), Vec::new()), "{context}: {commands:?}");
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [INTERRUPTED_RUNS]

#[rstest]
#[case::the_first_offer_works(0)]
#[case::the_first_offer_leaves_a_broken_server(1)]
#[tokio::test(start_paused = true)]
async fn a_replacement_cut_at_any_call_ends_like_an_uncut_one(
    #[case] failures: usize,
    #[values(Fault::LostRequest, Fault::LostReply, Fault::CrashBefore, Fault::CrashAfter)] fault: Fault,
) -> Result<(), SweepError<TestError>> {
    sweep(fault, 1, async |point| {
        let (memory, site, replacement) = (Memory::default(), Site::new(Servers::new(Idempotency::None)), replacement(Replacement { .. }));
        let environment = over(memory.clone());
        site.servers.fail_creations(failures);
        drop(point.run(perform(&over(memory.behind(point)), &site.behind(point), &replacement, &Policy::default())).await);
        assert_eq!(site.unrecorded(&recorded(&environment).await?), [], "{point}");
        sleep(environment.lease * 2).await;
        let ended = finish(&environment, &site, &replacement).await?;
        assert_matches!(ended, None, "{point}");
        let record = recorded(&environment).await?;
        assert_settled(&site, &record, &replaced(2), &point.to_string());
        let server = record.outputs().and_then(|outputs| outputs.values.as_ref()).map(|server| &server.identity);
        assert_eq!(server, site.servers.objects().first().map(|found| &found.identity), "{point}");
        Ok(())
    })
    .await
    .map(drop)
}

#[rstest]
#[case::no_offer_works(|| {
    let site = Site::new(Servers::new(Idempotency::None));
    site.servers.fail_creations(usize::MAX);
    site
})]
#[case::the_new_server_cannot_be_resized(Site::without_capacity)]
#[tokio::test(start_paused = true)]
async fn an_undo_cut_at_any_call_restores_the_former_server_and_records_the_first_failure(
    #[case] prepared: fn() -> Site,
    #[values(Fault::LostRequest, Fault::LostReply, Fault::CrashBefore, Fault::CrashAfter)] fault: Fault,
) -> Result<(), SweepError<TestError>> {
    sweep(fault, 1, async |point| {
        let (memory, site, replacement) = (Memory::default(), prepared(), replacement(Replacement { .. }));
        let environment = over(memory.clone());
        drop(point.run(perform(&over(memory.behind(point)), &site.behind(point), &replacement, &Policy::default())).await);
        assert_eq!(site.unrecorded(&recorded(&environment).await?), [], "{point}");
        sleep(environment.lease * 2).await;
        let ended = finish(&environment, &site, &replacement).await?;
        assert_matches!(ended, Some(Unfinished::Failed(_)), "{point}");
        let record = recorded(&environment).await?;
        assert_settled(&site, &record, &restored(), &point.to_string());
        let reason = record.latest.as_ref().and_then(|request| request.outcome.as_ref()?.result.as_ref().err());
        assert!(reason.is_some_and(|reason| reason.contains("no capacity")), "{point}: {reason:?}");
        Ok(())
    })
    .await
    .map(drop)
}

#[rstest]
#[tokio::test(start_paused = true)]
async fn a_stop_a_drain_and_a_lost_claim_send_no_order_and_undo_nothing(
    #[values(Signal::Stop, Signal::Drain, Signal::TakeOver)] signal: Signal,
    #[values(true, false)] has_capacity: bool,
) -> Result<(), SweepError<TestError>> {
    Pause::before_each(1, async |pause| {
        let (point, memory, policy) = (Arc::clone(&pause.point), Memory::default(), Policy::default());
        let site = if has_capacity { Site::new(Servers::new(Idempotency::None)) } else { Site::without_capacity() };
        let (environment, replacement) = (over(memory.clone()), replacement(Replacement { .. }));
        let (store, paused_site) = (over(memory.behind(&point)), site.behind(&point));
        let mut running = pin!(perform(&store, &paused_site, &replacement, &policy));
        let interruption = pause.during(running.as_mut()).await;
        match interruption {
            Ok(paused) => {
                let sent = site.servers.sent().len();
                let has_reached_the_run = match signal {
                    Signal::Stop => {
                        policy.stop.cancel();
                        true
                    }
                    Signal::Drain => {
                        policy.drain.cancel();
                        true
                    }
                    Signal::TakeOver => !environment.take_over(&Scope::everything()).await?.is_empty(),
                };
                paused.resume();
                drop(running.await);
                let later = site.servers.sent().len();
                assert!(later == sent || !has_reached_the_run, "{point}: {later} orders, {sent} before the signal");
            }
            Err(Unreached { output, .. }) => drop(output?),
        }
        let ended = finish(&environment, &site, &replacement).await?;
        assert_eq!(ended.is_none(), has_capacity, "{point}: {ended:?}");
        assert_settled(&site, &recorded(&environment).await?, &if has_capacity { replaced(2) } else { restored() }, &point.to_string());
        assert!(!has_capacity || !site.commands.lock().contains(&Command::Restoring), "{point}: a replacement that nothing refused was undone");
        Ok(())
    })
    .await
    .map(drop)
}

#[tokio::test(start_paused = true)]
async fn a_stage_that_completes_while_the_run_drains_is_not_repeated() -> Result<(), TestError> {
    let (environment, site, replacement) = (over(Memory::default()), Site::new(Servers::new(Idempotency::None)), replacement(Replacement { .. }));
    let (policy, pause) = (Policy::default(), Pause::before(0));
    let switching = Site { point: Arc::clone(&pause.point), ..site.clone() };
    let mut running = pin!(perform(&environment, &switching, &replacement, &policy));
    let paused = pause.during(running.as_mut()).await.map_err(|_| TestError::Fixture)?;
    policy.drain.cancel();
    paused.resume();
    assert_matches!(running.await?, Some(Unfinished::Withheld(_)));
    assert_matches!(recorded(&environment).await?.stage::<Stage>(), Some(Stage::Removing { .. }));
    assert_matches!(finish(&environment, &site, &replacement).await?, None);
    assert_settled(&site, &recorded(&environment).await?, &replaced(2), "after the next run");
    assert_eq!(*site.commands.lock(), [Command::Ordering, Command::Reviewing, Command::Stopping, Command::Switching, Command::Removing]);
    Ok(())
}

#[property_test]
fn a_takeover_during_a_replacement_leaves_one_server(schedule: Schedule) {
    let (observed, unfinished, unrecorded) = block_on_paused(async {
        let (environment, site, replacement) = (over(Memory::default()), Site::new(Servers::new(Idempotency::None)), replacement(Replacement { .. }));
        let (first, second) = (Policy::default(), Policy::default());
        let takeover = async {
            environment.take_over(&Scope::everything()).await?;
            perform(&environment, &site, &replacement, &second).await
        };
        schedule.run([perform(&environment, &site, &replacement, &first).boxed_local(), takeover.boxed_local()]).await;
        let ended = finish(&environment, &site, &replacement).await?;
        let record = recorded(&environment).await?;
        Ok::<_, TestError>((site.observed(), ended.is_some() || record.open().is_some(), site.unrecorded(&record)))
    })??;
    prop_assert_eq!((observed, unfinished, unrecorded), (replaced(2), false, Vec::new()));
}

// --- [FAILURES]

#[tokio::test(start_paused = true)]
async fn a_failed_undo_tells_both_failures_and_goes_on_in_the_next_run() -> Result<(), TestError> {
    let (calls, replacement) = (Failpoint::off(), replacement(Replacement { .. }));
    let uncut = perform(&over(Memory::default()), &Site::without_capacity().behind(&calls), &replacement, &Policy::default()).await?;
    assert_matches!(&uncut, Some(Unfinished::Failed(failure)) if is_without_capacity(failure), "{uncut:?}");
    let (environment, site) = (over(Memory::default()), Site::without_capacity());
    let cut = perform(&environment, &site.behind(&Fault::LostRequest.at(calls.calls() - 1)), &replacement, &Policy::default()).await?;
    assert_matches!(&cut, Some(Unfinished::Failed(TestError::Unrestored { source, .. })) if is_without_capacity(source), "{cut:?}");
    assert_matches!(recorded(&environment).await?.stage::<Stage>(), Some(Stage::Restoring { .. }));
    let ended = finish(&environment, &site, &replacement).await?;
    assert_matches!(ended, Some(Unfinished::Failed(TestError::Change(ChangeError { fault: errors::Fault::Rejected(_), .. }))));
    assert_settled(&site, &recorded(&environment).await?, &restored(), "after the second run");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_failure_past_the_point_of_no_return_stays_open_until_a_later_run_finishes() -> Result<(), TestError> {
    let (environment, site, replacement) = (over(Memory::default()), Site::new(Servers::new(Idempotency::None)), replacement(Replacement { .. }));
    site.is_route_locked.store(true, Ordering::Relaxed);
    let failed = perform(&environment, &site, &replacement, &Policy::default()).await?;
    assert_matches!(failed, Some(Unfinished::Failed(TestError::Fixture)));
    assert_matches!(recorded(&environment).await?.stage::<Stage>(), Some(Stage::Switching { .. }));
    let withdrawn = decide(&environment, |record| record.withdraw("too late".to_owned(), Stage::undo)).await;
    assert_matches!(withdrawn, Err(TestError::Change(ChangeError { fault: errors::Fault::Irreversible, .. })));
    site.is_route_locked.store(false, Ordering::Relaxed);
    assert_matches!(finish(&environment, &site, &replacement).await?, None);
    assert_settled(&site, &recorded(&environment).await?, &replaced(2), "after the second run");
    assert_eq!(*site.commands.lock(), [Command::Ordering, Command::Reviewing, Command::Stopping, Command::Switching, Command::Switching, Command::Removing]);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_procedure_with_nothing_to_undo_ends_and_keeps_its_server_on_record() -> Result<(), TestError> {
    let (environment, site) = (over(Memory::default()), Site::new(Servers::new(Idempotency::None)));
    let claim = environment.claim::<String, Record<Replacements>>(Scope::everything(), &holder("ann")).await?;
    let run = Run { limit: NonZero::<usize>::MIN, stop: CancellationToken::new(), records: Some(&claim), .. };
    let failed = replacement(Replacement { .. })
        .perform(&run, async |step| {
            let ordering = step.proceed(
                Stage::Ordering { offer: 1 },
                async |step, _| {
                    step.create(&site.servers, 1).await?;
                    Err::<Next<_, ObjectReference>, _>(TestError::Fixture)
                },
                |_, _| Undo::Nothing,
            );
            ordering.await.map(Outputs::new)
        })
        .await;
    claim.release().await?;
    assert_matches!(failed, Err(TestError::Fixture));
    let record = recorded(&environment).await?;
    let is_rejected = record.latest.as_ref().and_then(|request| request.outcome.as_ref()).is_some_and(|outcome| outcome.result.is_err());
    assert_eq!((record.open(), is_rejected, site.unrecorded(&record), record.abandoned.len()), (None, true, Vec::new(), 1), "{record:?}");
    Ok(())
}

// --- [TIME]

#[rstest]
#[case::without_a_limit(None, None)]
#[case::longer_than_the_wait(Some(60), None)]
#[case::shorter_than_the_wait(Some(25), Some(20))]
#[case::no_patience(Some(0), Some(0))]
#[tokio::test(start_paused = true)]
async fn a_wait_beyond_the_patience_of_a_run_leaves_the_request_open_and_the_claim_free(#[case] patience: Option<u64>, #[case] pending_after: Option<u64>) -> Result<(), TestError> {
    let site = Site { healthy_after: Duration::from_secs(45), ..Site::new(Servers::new(Idempotency::None)) };
    let (environment, replacement, policy) = (over(Memory::default()), replacement(Replacement { .. }), Policy { patience: patience.map(Duration::from_secs), ..Policy::default() });
    let ended = perform(&environment, &site, &replacement, &policy).await?;
    let is_pending = matches!(ended, Some(Unfinished::Pending(_)));
    assert_eq!((is_pending.then(|| site.opened.elapsed().as_secs()), is_pending || ended.is_none()), (pending_after, true), "{ended:?}");
    if is_pending {
        let record = recorded(&environment).await?;
        assert_matches!(record.stage::<Stage>(), Some(Stage::Reviewing { .. }));
        assert_eq!(record.open().and_then(|open| open.waiting.as_ref()).map(|waiting| waiting.awaited), Some(Awaited::Time), "the next run looks again");
        sleep(site.healthy_after).await;
        assert_matches!(perform(&environment, &site, &replacement, &policy).await?, None);
    }
    assert_settled(&site, &recorded(&environment).await?, &replaced(2), "once the server is healthy");
    Ok(())
}

#[rstest]
#[case::each_command_within_it_and_a_long_wait(10, 30, Ending::Replaced)]
#[case::check_beyond_it(0, 120, Ending::Restored)]
#[case::order_beyond_it(90, 0, Ending::Open)]
#[tokio::test(start_paused = true)]
async fn the_time_limit_of_a_change_counts_for_each_command_and_leaves_an_order_open(#[case] order: u64, #[case] check: u64, #[case] expected: Ending) -> Result<(), TestError> {
    let servers = Servers::new(Idempotency::None).delayed(Duration::ZERO, Duration::from_secs(order));
    let site = Site { healthy_after: Duration::from_mins(10), check: Duration::from_secs(check), ..Site::new(servers) };
    let (environment, replacement) = (over(Memory::default()), replacement(Replacement { .. }));
    let limited = Change { within: Some(Duration::from_mins(1)), ..replacement.clone() };
    let ended = perform(&environment, &site, &limited, &Policy::default()).await?;
    let record = recorded(&environment).await?;
    let actual = match &ended {
        None => Ending::Replaced,
        Some(Unfinished::Failed(failure)) if failure.pending() == Some(&Pending::Expired) && record.open().is_some() => Ending::Open,
        Some(Unfinished::Failed(failure)) if failure.pending() == Some(&Pending::Expired) => Ending::Restored,
        Some(_) => return Err(TestError::Fixture),
    };
    assert_eq!(actual, expected, "{ended:?}");
    let (record, observed) = match expected {
        Ending::Replaced => (record, replaced(2)),
        Ending::Restored => (record, restored()),
        Ending::Open => {
            assert_matches!(finish(&environment, &site, &replacement).await?, None);
            (recorded(&environment).await?, replaced(2))
        }
    };
    assert_settled(&site, &record, &observed, "at the end");
    Ok(())
}

// --- [DECISIONS]

#[tokio::test(start_paused = true)]
async fn an_approval_from_outside_takes_effect_in_the_next_run() -> Result<(), TestError> {
    let (environment, site, replacement) = (over(Memory::default()), Site::new(Servers::new(Idempotency::None)), replacement(Replacement { needs_approval: true, .. }));
    assert_matches!(perform(&environment, &site, &replacement, &Policy::default()).await?, Some(Unfinished::Pending(_)));
    let (sent, waiting) = (site.servers.sent().len(), recorded(&environment).await?.open().and_then(|open| open.waiting.clone()));
    assert_eq!(waiting.as_ref().map(|waiting| (waiting.reason.as_str(), waiting.awaited)), Some(("an approval", Awaited::Action)));
    assert_matches!(perform(&environment, &site, &replacement, &Policy::default()).await?, Some(Unfinished::Pending(_)));
    let still_waiting = recorded(&environment).await?.open().and_then(|open| open.waiting.clone());
    assert_eq!((site.servers.sent().len(), still_waiting), (sent, waiting), "a run that still waits orders nothing and keeps the time of its first question");
    let approve = |stage: Stage| match stage {
        Stage::Reviewing { server, .. } => Ok(Stage::Reviewing { server, is_approved: true }),
        _ => Err(errors::Fault::Stale),
    };
    decide(&environment, |record| record.revise(approve)).await?;
    assert_matches!(finish(&environment, &site, &replacement).await?, None);
    assert_settled(&site, &recorded(&environment).await?, &replaced(2), "after the approval");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_withdrawal_from_outside_is_undone_in_the_next_run() -> Result<(), TestError> {
    let (environment, site, replacement) = (over(Memory::default()), Site::new(Servers::new(Idempotency::None)), replacement(Replacement { needs_approval: true, .. }));
    assert_matches!(perform(&environment, &site, &replacement, &Policy::default()).await?, Some(Unfinished::Pending(_)));
    decide(&environment, |record| record.withdraw("too expensive".to_owned(), Stage::undo)).await?;
    let ended = finish(&environment, &site, &replacement).await?;
    assert!(is_withdrawn(ended.as_ref(), "too expensive"), "{ended:?}");
    assert_settled(&site, &recorded(&environment).await?, &restored(), "after the withdrawal");
    assert_eq!(*site.commands.lock(), [Command::Ordering, Command::Reviewing, Command::Restoring]);
    Ok(())
}

#[rstest]
#[case::which_created_a_server(Fault::CrashAfter)]
#[case::which_never_arrived(Fault::CrashBefore)]
#[tokio::test(start_paused = true)]
async fn a_withdrawal_waits_for_the_answer_to_an_open_order_and_for_nothing_else(
    #[case] fault: Fault,
    #[values(Duration::ZERO, Duration::from_hours(10))] next_wait: Duration,
) -> Result<(), TestError> {
    let site = Site { healthy_after: next_wait, interval: next_wait, ..Site::new(Servers::new(Idempotency::None)) };
    let (environment, replacement) = (over(Memory::default()), replacement(Replacement { .. }));
    cut(fault, &environment, &site, &replacement).await?;
    let revised = decide(&environment, |record| record.revise(|_: Stage| Ok::<_, errors::Fault>(Stage::Ordering { offer: 2 }))).await;
    assert_matches!(revised, Err(TestError::Change(ChangeError { fault: errors::Fault::Open, .. })));
    decide(&environment, |record| record.withdraw("too expensive".to_owned(), Stage::undo)).await?;
    let ended = finish(&environment, &site, &replacement).await?;
    assert!(is_withdrawn(ended.as_ref(), "too expensive"), "{ended:?}");
    assert_settled(&site, &recorded(&environment).await?, &restored(), "after the withdrawal");
    assert_eq!(*site.commands.lock(), [Command::Ordering, Command::Ordering, Command::Restoring]);
    assert!(site.opened.elapsed() < Duration::from_mins(10), "undone after {:?}", site.opened.elapsed());
    Ok(())
}

#[rstest]
#[case::which_can_be_undone(false, &[Command::Ordering, Command::Reviewing, Command::Restoring])]
#[case::which_is_past_the_point_of_no_return(true, &[Command::Ordering, Command::Reviewing, Command::Stopping, Command::Switching, Command::Switching, Command::Removing])]
#[tokio::test(start_paused = true)]
async fn a_newer_replacement_first_ends_an_open_one(#[case] is_switching: bool, #[case] ending: &[Command]) -> Result<(), TestError> {
    let (environment, site) = (over(Memory::default()), Site::new(Servers::new(Idempotency::None)));
    site.is_route_locked.store(is_switching, Ordering::Relaxed);
    let former = replacement(Replacement { needs_approval: !is_switching, .. });
    assert_matches!(perform(&environment, &site, &former, &Policy::default()).await?, Some(Unfinished::Failed(_) | Unfinished::Pending(_)));
    site.is_route_locked.store(false, Ordering::Relaxed);
    let newer = Change { supersedes: true, scope: Some("another account".to_owned()), ..replacement(Replacement { size: 3, .. }) };
    let ended = perform(&environment, &site, &newer, &Policy::default()).await?;
    assert_matches!(ended, None);
    let record = recorded(&environment).await?;
    assert_eq!((site.observed(), record.open(), record.abandoned.len()), (replaced(3), None, 0));
    assert_eq!(record.current.as_ref().map(|request| request.work), Some(newer.work));
    let expected = [ending, &[Command::Ordering, Command::Reviewing, Command::Stopping, Command::Switching, Command::Removing]].concat();
    assert_eq!(*site.commands.lock(), expected);
    Ok(())
}

#[rstest]
#[case::which_began_nothing(Action::Run, Action::Run, true, replaced(3))]
#[case::which_began_nothing_with_nothing_new(Action::Run, Action::Keep, true, restored())]
#[case::which_removes(Action::Remove, Action::Run, false, restored())]
#[tokio::test(start_paused = true)]
async fn a_newer_replacement_takes_the_place_of_an_open_request(
    #[case] action: Action,
    #[case] newer: Action,
    #[case] is_replaced: bool,
    #[case] observed: (Vec<Server>, Option<Server>),
) -> Result<(), TestError> {
    let (environment, site) = (over(Memory::default()), Site::new(Servers::new(Idempotency::None)));
    let open = Request { id: Uuid::from_u128(9), at: Timestamp::now(), action, work: Replacement { .. }, basis: None, .. };
    decide(&environment, |record| {
        record.latest = Some(open);
        Ok(())
    })
    .await?;
    let newer = Change { action: newer, supersedes: true, ..replacement(Replacement { size: 3, .. }) };
    let ended = perform(&environment, &site, &newer, &Policy::default()).await?;
    let is_open = recorded(&environment).await?.open().is_some();
    let is_refused = matches!(&ended, Some(Unfinished::Failed(TestError::Change(ChangeError { fault: errors::Fault::Open, .. }))));
    assert_eq!((ended.is_none(), is_refused, is_open, site.observed()), (is_replaced, !is_replaced, !is_replaced, observed), "{ended:?}");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_finished_replacement_that_runs_again_drops_the_request_begun_after_it() -> Result<(), TestError> {
    let (environment, site, replacement) = (over(Memory::default()), Site::new(Servers::new(Idempotency::None)), replacement(Replacement { .. }));
    assert_matches!(perform(&environment, &site, &replacement, &Policy::default()).await?, None);
    let (finished, commands) = (recorded(&environment).await?, site.commands.lock().clone());
    decide(&environment, |record| {
        record.latest = Some(Request { id: Uuid::from_u128(9), at: Timestamp::now(), action: Action::Run, work: Replacement { size: 3, .. }, basis: record.basis(), .. });
        Ok(())
    })
    .await?;
    let repeated = Change { supersedes: true, ..replacement };
    assert_matches!(perform(&environment, &site, &repeated, &Policy::default()).await?, None);
    assert_eq!((recorded(&environment).await?, site.commands.lock().clone()), (finished, commands));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_settling_run_looks_at_the_open_order_and_sends_nothing() -> Result<(), TestError> {
    let (environment, site, replacement) = (over(Memory::default()), Site::new(Servers::new(Idempotency::None)), replacement(Replacement { .. }));
    cut(Fault::CrashAfter, &environment, &site, &replacement).await?;
    let settled = perform(&environment, &site, &replacement, &Policy { settles: true, ..Policy::default() }).await?;
    assert_matches!(&settled, Some(Unfinished::Failed(failure)) if failure.pending() == Some(&Pending::Unobserved), "{settled:?}");
    assert_eq!((site.servers.sent().len(), recorded(&environment).await?.stage::<Stage>()), (1, Some(Stage::Ordering { offer: 1 })));
    assert_matches!(finish(&environment, &site, &replacement).await?, None);
    assert_settled(&site, &recorded(&environment).await?, &replaced(2), "after the next run");
    Ok(())
}

// --- [ORDERS_OF_A_STAGE]

#[rstest]
#[case::as_reviewed(Server::new(1), true)]
#[case::changed_since(Server::new(9), false)]
#[tokio::test(start_paused = true)]
async fn the_first_order_of_a_procedure_needs_the_reviewed_server(#[case] live: Server, #[case] is_reviewed: bool) -> Result<(), TestError> {
    let servers = Servers::new(Idempotency::Name);
    let held = servers.insert(live, Some(Owner::Request(Uuid::from_u128(7))));
    let claim = claim_state::<TestResources<String, (), Resize>>().await?;
    let run = Run { limit: NonZero::<usize>::MIN, stop: CancellationToken::new(), records: Some(&claim), .. };
    let resizing = Change { observed: Some(Server::new(1)), ..change("server".to_owned(), Action::Update, ()) };
    let resized = resizing.perform(&run, async |step| {
        let stages = async |step: &mut Step<'_, _, TestError>, stage| match stage {
            Resize::Draining => Ok(Next::Stage(Resize::Ordering)),
            Resize::Ordering => {
                step.change(&servers, &held, Update::Stop, None).await?;
                step.change(&servers, &held, Update::Resize(2), None).await?;
                Ok(Next::Complete(()))
            }
        };
        step.proceed(Resize::Draining, stages, |_, _| Undo::Irreversible).await.map(|()| Outputs::default())
    });
    let resized = resized.await;
    let is_stale = matches!(&resized, Err(TestError::Supplier(Failure::Change(ChangeError { fault: errors::Fault::Stale, .. }))));
    assert_eq!((resized.is_ok(), is_stale, servers.sent().len()), if is_reviewed { (true, false, 2) } else { (false, true, 0) }, "{resized:?}");
    Ok(claim.release().await?)
}

#[rstest]
#[case::a_time_beyond_the_patience(Until::After(Duration::from_hours(1)), Awaited::Time)]
#[case::a_later_run(Until::NextRun, Awaited::NextRun)]
#[case::a_person(Until::Action, Awaited::Action)]
#[tokio::test(start_paused = true)]
async fn a_record_says_what_its_stage_waits_for(#[case] until: Until, #[case] awaited: Awaited) -> Result<(), TestError> {
    let (claim, address) = (claim_state::<TestResources<String, (), Purchase>>().await?, "server".to_owned());
    let run = Run { limit: NonZero::<usize>::MIN, stop: CancellationToken::new(), patience: Some(Duration::ZERO), records: Some(&claim), .. };
    let waiting = change(address.clone(), Action::Run, ()).perform(&run, async |step| {
        let stages = async |_: &mut Step<'_, _, TestError>, stage| Ok(Next::<_, ()>::Wait { stage, until, reason: "a purchase".to_owned() });
        step.proceed(Purchase, stages, |_, _| Undo::Irreversible).await.map(|()| Outputs::default())
    });
    assert!(waiting.await.is_err_and(|failure| matches!(failure.pending(), Some(Pending::Awaiting(_)))));
    let recorded = claim.state().get(&address).and_then(Record::open).and_then(|open| open.waiting.as_ref()).map(|waiting| waiting.awaited);
    assert_eq!(recorded, Some(awaited));
    Ok(claim.release().await?)
}

#[tokio::test(start_paused = true)]
async fn a_withdrawal_that_changes_no_stage_goes_on_with_the_server_it_has() -> Result<(), TestError> {
    let (servers, address) = (Servers::new(Idempotency::Name), "server".to_owned());
    let claim = claim_state::<TestResources<String, (), Purchase>>().await?;
    let run = Run { limit: NonZero::<usize>::MIN, stop: CancellationToken::new(), records: Some(&claim), .. };
    let buying = async |is_approved: bool| {
        let buying = change(address.clone(), Action::Create, ()).perform(&run, async |step| {
            let stages = async |step: &mut Step<'_, _, TestError>, stage| {
                step.create(&servers, 1).await?;
                Ok(if is_approved { Next::Complete(()) } else { Next::Wait { stage, until: Until::Action, reason: "an approval".to_owned() } })
            };
            step.proceed(Purchase, stages, |stage, _| Undo::Stage(stage)).await.map(|()| Outputs::default())
        });
        buying.await
    };
    assert!(buying(false).await.is_err_and(|failure| matches!(failure.pending(), Some(Pending::Awaiting(_)))));
    let mut record = claim.state().get(&address).cloned().ok_or(TestError::Fixture)?;
    let withdrawn = record.withdraw("no longer needed".to_owned(), |stage: Purchase, _: Cause<'_, TestError>| Undo::Stage(stage));
    withdrawn.map_err(|fault| ChangeError { address: address.clone(), request: None, fault })?;
    claim.set(address.clone(), Some(record)).await?;
    buying(true).await?;
    assert_eq!((servers.objects().len(), claim.state().get(&address).map(|record| record.abandoned.len())), (1, Some(0)));
    Ok(claim.release().await?)
}
