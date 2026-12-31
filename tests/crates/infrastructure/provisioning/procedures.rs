use core::future::pending;
use core::time::Duration;

use futures::future::OptionFuture;
use rstest::rstest;
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, sleep};
use zirbana_accounts::{Guarantees, Idempotency, ObjectReference, Observation, ProviderError, Refusal, Supplier};
use zirbana_faults::{Failpoint, Fault, SweepError, sweep};
use zirbana_provisioning::errors::{self, ChangeError, Failure, Pending};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::{Action, Change, Conflict};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::procedure::{Awaited, Cause, Next, Undo, Until};
use zirbana_provisioning::record::{Record, Request};
use zirbana_provisioning::resources::Resources;
use zirbana_state::{Scope, StateFailure};
use zirbana_state_tests::holder;

use crate::servers::{Answer, NO_CAPACITY, SIGNATURE, Server, Update, lost};
use crate::site::{CREATE, HOUR, MINUTE, Machines, Outcome, Site, address};

// --- [VALUES] --------------------------------------------------------------------------

const APPROVAL: &str = "an approval";

const HEALTH: &str = "a healthy answer";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Replacement {
    pub(super) size: u32,
    pub(super) offers: usize = 2,
    pub(super) approvals: usize = 0,
    pub(super) check: Option<Duration> = None,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, strum::EnumDiscriminants)]
#[strum_discriminants(name(Command))]
pub(super) enum Stage {
    Ordering { offer: usize },
    Reviewing { server: ObjectReference, approvals: usize },
    Stopping { server: ObjectReference },
    Switching { server: ObjectReference },
    Removing { server: ObjectReference },
    Restoring { server: Option<ObjectReference>, reason: String },
}

impl Stage {
    pub(super) const fn server(&self) -> Option<&ObjectReference> {
        match self {
            Self::Ordering { .. } => None,
            Self::Reviewing { server, .. } | Self::Stopping { server } | Self::Switching { server } | Self::Removing { server } => Some(server),
            Self::Restoring { server, .. } => server.as_ref(),
        }
    }

    fn undo(self, cause: Cause<'_, Failure<String, ProviderError>>) -> Undo<Self> {
        let reason = cause.to_string();
        match self {
            Self::Ordering { .. } => Undo::Stage(Self::Restoring { server: None, reason }),
            Self::Reviewing { server, .. } | Self::Stopping { server } => Undo::Stage(Self::Restoring { server: Some(server), reason }),
            Self::Switching { .. } | Self::Removing { .. } => Undo::Irreversible,
            Self::Restoring { .. } => Undo::Stage(self),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Site {
    pub(super) async fn replace(&self, step: &mut Step<'_, Machines, Failure<String, ProviderError>>, work: Replacement) -> Result<Outputs<Machines>, Failure<String, ProviderError>> {
        let servers: &dyn Supplier<Server> = &self.servers;
        let former = step.record.outputs().and_then(Machines::object).cloned().ok_or_else(|| step.refused(errors::Fault::Stale))?;
        let replacing = step.proceed(
            Stage::Ordering { offer: 1 },
            async |step, stage| {
                self.commands.lock().push(Command::from(&stage));
                match stage {
                    Stage::Ordering { offer } => match step.create(servers, 1).await {
                        Err(Failure::Change(ChangeError { fault: errors::Fault::Rejected { .. }, .. })) if offer < work.offers => Ok(Next::Stage(Stage::Ordering { offer: offer + 1 })),
                        created => {
                            let (server, _) = created?;
                            for update in [Update::Stop, Update::Resize(work.size), Update::Start] {
                                step.change(servers, &server, update, None).await?;
                            }
                            let reviewing = Stage::Reviewing { server, approvals: 0 };
                            Ok(self.once_healthy(reviewing.clone(), reviewing))
                        }
                    },
                    Stage::Reviewing { approvals, .. } if approvals < work.approvals => Ok(Next::Wait { stage, until: Until::Action, reason: APPROVAL.to_owned() }),
                    Stage::Reviewing { server, approvals } => {
                        step.bounded(OptionFuture::from(work.check.map(sleep))).await?;
                        let stopping = Stage::Stopping { server: server.clone() };
                        Ok(self.once_healthy(Stage::Reviewing { server, approvals }, stopping))
                    }
                    Stage::Stopping { server } => {
                        step.change(servers, &former, Update::Stop, None).await?;
                        Ok(Next::Stage(Stage::Switching { server }))
                    }
                    Stage::Switching { server } => {
                        let switching = async {
                            *self.route.lock() = Some(server.identity.id.clone());
                            Ok(())
                        };
                        step.perform(self.point.call(switching, lost)).await??;
                        Ok(Next::Stage(Stage::Removing { server }))
                    }
                    Stage::Removing { server } => {
                        step.remove(servers, &former).await?;
                        self.clear(step).await?;
                        Ok(Next::Complete(server))
                    }
                    Stage::Restoring { server, reason } => {
                        step.change(servers, &former, Update::Start, None).await?;
                        if let Some(server) = &server {
                            step.remove(servers, server).await?;
                        }
                        self.clear(step).await?;
                        Ok(Next::Undone { reason })
                    }
                }
            },
            Stage::undo,
        );
        replacing.await.map(Outputs::new)
    }

    fn once_healthy(&self, reviewing: Stage, next: Stage) -> Next<Stage, ObjectReference> {
        match self.healthy.saturating_duration_since(Instant::now()) {
            Duration::ZERO => Next::Stage(next),
            left => Next::Wait { stage: reviewing, until: Until::After(left.min(Duration::from_secs(10))), reason: HEALTH.to_owned() },
        }
    }

    async fn decide(&self, decision: impl FnOnce(&mut Record<Machines>) -> Result<(), errors::Fault>) -> Result<Outcome, StateFailure> {
        let (environment, eve) = (self.environment(), holder("eve"));
        let deciding = environment.claim::<String, Record<Machines>>(Scope::everything(), &eve).until(pending::<()>()).during(async |claim| {
            let mut record = claim.state().get(&address()).cloned().unwrap_or_default();
            let decided = decision(&mut record).map_err(|fault| Failure::Change(ChangeError { address: address(), request: None, fault }));
            claim.set(address(), Some(record)).await?;
            Ok::<_, StateFailure>(decided)
        });
        Ok(deciding.await?.map_or_else(Outcome::from, |()| Outcome::Completed))
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn awaiting(reason: &str) -> Outcome { Outcome::Pending(Pending::Awaiting(reason.to_owned())) }

async fn serving() -> Result<Site, StateFailure> { Site::with(Guarantees { .. }, [[CREATE].into()]).await }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [DECISIONS]

#[rstest]
#[case::while_its_server_is_unhealthy(10 * HOUR)]
#[case::whose_server_works(Duration::ZERO)]
#[tokio::test(start_paused = true)]
async fn a_replacement_can_be_withdrawn_until_it_switches(
    #[case] unhealthy: Duration,
    #[values(Idempotency::Name, Idempotency::None)] idempotency: Idempotency,
    #[values(Fault::CrashBefore, Fault::CrashAfter)] fault: Fault,
) -> Result<(), SweepError<StateFailure>> {
    sweep(fault, 1, async |point| {
        let site = Site::with(Guarantees { idempotency, .. }, [[CREATE].into()]).await?;
        let site = Site { healthy: site.healthy + unhealthy, patience: Some(Duration::ZERO), ..site };
        let change = site.change(Replacement { size: 2, .. }).await?;
        drop(point.run(site.behind(point).perform(&change)).await);
        let expected = match site.record().await?.stage::<Stage>() {
            None => None,
            Some(Stage::Switching { .. } | Stage::Removing { .. }) => Some((Outcome::Irreversible, Outcome::Completed, 2)),
            Some(Stage::Ordering { .. } | Stage::Reviewing { .. } | Stage::Stopping { .. } | Stage::Restoring { .. }) => Some((Outcome::Completed, Outcome::Rejected("too expensive".to_owned()), 1)),
        };
        let withdrawn = site.decide(|record| record.withdraw("too expensive".to_owned(), Stage::undo)).await?;
        let Some((decided, ended, size)) = expected else {
            assert_eq!(withdrawn, Outcome::Stale, "{point}: nothing is open");
            return Ok(());
        };
        assert_eq!((withdrawn, site.finish(&change).await?.0, site.settled().await?), (decided, ended, Ok(vec![Server { size, .. }])), "{point}");
        Ok(())
    })
    .await
}

#[rstest]
#[tokio::test(start_paused = true)]
async fn a_newer_replacement_ends_the_cut_one_first(#[values(Fault::CrashBefore, Fault::CrashAfter)] fault: Fault) -> Result<(), SweepError<StateFailure>> {
    sweep(fault, 1, async |point| {
        let site = Site::with(Guarantees { idempotency: Idempotency::Name, .. }, [[CREATE].into()]).await?;
        let change = site.change(Replacement { size: 2, .. }).await?;
        drop(point.run(site.behind(point).perform(&change)).await);
        let newer = Change { scope: Some("another account".to_owned()), ..site.change(Replacement { size: 3, .. }).await? };
        assert_eq!((site.perform(&newer).await?, site.settled().await?), (Outcome::Completed, Ok(vec![Server { size: 3, .. }])), "{point}");
        Ok(())
    })
    .await
}

#[rstest]
#[case::which_began_nothing(Action::Update, Action::Update, Outcome::Completed, 3)]
#[case::which_began_nothing_with_nothing_new(Action::Update, Action::Keep, Outcome::Completed, 1)]
#[case::unless_it_removes(Action::Remove, Action::Update, Outcome::Open, 1)]
#[tokio::test(start_paused = true)]
async fn a_newer_replacement_takes_the_place_of_a_request(#[case] open: Action, #[case] action: Action, #[case] expected: Outcome, #[case] size: u32) -> Result<(), StateFailure> {
    let site = serving().await?;
    let intended = site.decide(|record| record.intend(&address(), Request::new(open, Replacement { size: 2, .. })).map(drop).map_err(|refused| refused.fault)).await?;
    let newer = Change { action, ..site.change(Replacement { size: 3, .. }).await? };
    assert_eq!((intended, site.perform(&newer).await?, site.servers.observed()), (Outcome::Completed, expected.clone(), vec![Server { size, .. }]));
    assert_eq!(site.record().await?.open().is_some(), expected == Outcome::Open);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_amended_request_keeps_its_open_order() -> Result<(), SweepError<StateFailure>> {
    sweep(Fault::CrashBefore, 1, async |point| {
        let site = serving().await?;
        site.servers.answer([Answer::Awaiting(HOUR)]);
        let change = site.change(Replacement { size: 2, .. }).await?;
        assert_eq!(site.perform(&change).await?, awaiting(SIGNATURE));
        let (record, sent) = (site.record().await?, site.servers.sent().len());
        let amended = Change { conflict: Conflict::Amend, ..site.change(Replacement { size: 3, .. }).await? };
        assert_eq!(site.perform(&Change { conflict: Conflict::Refuse, ..amended.clone() }).await?, Outcome::Open);
        assert_eq!(site.record().await?, record, "a refused change leaves the open request as it was");
        sleep(HOUR).await;
        drop(point.run(site.behind(point).perform(&amended)).await);
        let current = site.record().await?;
        let has_amended = current.last().is_some_and(|request| request.work == amended.work);
        assert!(has_amended || site.servers.sent().len() == sent, "{point}: an order went out for work that is not on record");
        assert_eq!((site.finish(&amended).await?.0, site.settled().await?), (Outcome::Completed, Ok(vec![Server { size: 3, .. }])), "{point}");
        let (ordered, ended) = (record.open().map(|open| (open.id, open.orders.first().map(|order| order.id))), site.record().await?);
        let owner = site.servers.objects().first().and_then(Observation::owning_request);
        assert_eq!(ended.basis().map(|id| (id, owner)), ordered, "{point}: the request and its order keep their IDs");
        Ok(())
    })
    .await
}

#[tokio::test(start_paused = true)]
async fn an_approval_from_outside_takes_effect_in_the_next_run() -> Result<(), StateFailure> {
    let site = serving().await?;
    let change = site.change(Replacement { size: 2, approvals: 1, .. }).await?;
    assert_eq!(site.perform(&change).await?, awaiting(APPROVAL));
    let (sent, waiting) = (site.servers.sent(), site.record().await?.open().and_then(Request::waiting));
    assert_eq!(waiting.as_ref().map(|waiting| waiting.awaited), Some(Awaited::Action));
    assert_eq!((site.perform(&change).await?, site.servers.sent()), (awaiting(APPROVAL), sent), "a run that still waits orders nothing");
    assert_eq!(site.record().await?.open().and_then(Request::waiting), waiting, "it keeps the time of its first question");
    let approve = |stage: Stage| if let Stage::Reviewing { server, approvals } = stage { Ok(Stage::Reviewing { server, approvals: approvals + 1 }) } else { Err(errors::Fault::Stale) };
    assert_eq!(site.decide(|record| record.revise(approve)).await?, Outcome::Completed);
    assert_eq!((site.perform(&change).await?, site.servers.observed()), (Outcome::Completed, vec![Server { size: 2, .. }]));
    Ok(())
}

// --- [STAGES]

#[tokio::test(start_paused = true)]
async fn a_stage_ends_once_its_orders_have_their_answers() -> Result<(), StateFailure> {
    let site = Site::new(Guarantees { .. });
    site.servers.answer([Answer::Awaiting(HOUR)]);
    let (change, [former, next]) = (site.change([CREATE]).await?, [1, 2].map(|offer| Stage::Ordering { offer }));
    let entering = async || {
        let program = site.run(&change, async |step| {
            step.enter(&former).await?;
            let created = step.create(&site.servers, 1).await;
            step.enter(&next).await?;
            assert_eq!(step.request.orders, [], "an order of the former stage would answer for one of the next");
            created.map(|(server, _)| Outputs::new(server))
        });
        program.await
    };
    let revised = async || site.decide(|record| record.revise(|_: Stage| Ok::<_, errors::Fault>(next.clone()))).await;
    assert_eq!((entering().await?, revised().await?), (Outcome::Open, Outcome::Open));
    let record = site.record().await?;
    assert_eq!((record.stage(), record.open().map(|open| open.orders.len())), (Some(former.clone()), Some(1)));
    sleep(HOUR).await;
    assert_eq!((entering().await?, site.servers.observed()), (Outcome::Completed, vec![Server { size: 1, .. }]));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_withdrawal_without_another_stage_keeps_the_server() -> Result<(), StateFailure> {
    let site = Site::new(Guarantees { .. });
    let change = site.change([CREATE]).await?;
    let buying = async |next: fn(Stage, ObjectReference) -> Next<Stage, ObjectReference>| {
        let program = site.run(&change, async |step| {
            let ordering = async |step: &mut Step<'_, Machines, Failure<String, ProviderError>>, stage| Ok(next(stage, step.create(&site.servers, 1).await?.0));
            step.proceed(Stage::Ordering { offer: 1 }, ordering, |stage, _| Undo::Stage(stage)).await.map(Outputs::new)
        });
        program.await
    };
    assert_eq!(buying(|stage, _| Next::Wait { stage, until: Until::Action, reason: APPROVAL.to_owned() }).await?, awaiting(APPROVAL));
    let withdrawn = site.decide(|record| record.withdraw("no longer needed".to_owned(), |stage: Stage, _: Cause<'_, Failure<String, ProviderError>>| Undo::Stage(stage)));
    assert_eq!((withdrawn.await?, buying(|_, server| Next::Complete(server)).await?), (Outcome::Completed, Outcome::Completed));
    assert_eq!((site.servers.objects().len(), site.record().await?.abandoned.len()), (1, 0));
    Ok(())
}

// --- [FAILURES]

#[tokio::test(start_paused = true)]
async fn a_failed_undo_goes_on_in_the_next_run() -> Result<(), StateFailure> {
    let prepared = async || {
        let site = serving().await?;
        site.servers.limit(1);
        let change = site.change(Replacement { size: 2, .. }).await?;
        Ok::<_, StateFailure>((site, change))
    };
    let (calls, refused, (whole, change)) = (Failpoint::off(), Outcome::Refused(Some(Refusal::State(NO_CAPACITY))), prepared().await?);
    assert_eq!(Site { servers: whole.servers.behind(&calls), ..whole }.perform(&change).await?, refused);
    let (site, change) = prepared().await?;
    let cut = Site { servers: site.servers.behind(&Fault::LostRequest.at(calls.calls() - 1)), ..site.clone() }.perform(&change).await?;
    let stage = site.record().await?.stage::<Stage>().as_ref().map(Command::from);
    assert_eq!((cut, stage), (Outcome::Unrestored(Box::new(refused)), Some(Command::Restoring)));
    let ended = site.perform(&change).await?;
    assert!(matches!(&ended, Outcome::Rejected(reason) if reason.contains(NO_CAPACITY)), "{ended:?}");
    assert_eq!(site.servers.observed(), [Server { size: 1, .. }]);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_procedure_with_nothing_to_undo_leaves_its_server_on_record() -> Result<(), StateFailure> {
    let site = Site::new(Guarantees { .. });
    let change = site.change([CREATE]).await?;
    let ending = site.run(&change, async |step| {
        let failing = async |step: &mut Step<'_, Machines, Failure<String, ProviderError>>, _| {
            step.create(&site.servers, 1).await?;
            Err::<Next<_, ObjectReference>, _>(Failure::Effect(lost()))
        };
        step.proceed(Stage::Ordering { offer: 1 }, failing, |_, _| Undo::Nothing).await.map(Outputs::new)
    });
    let (ended, record) = (ending.await?, site.record().await?);
    assert_eq!((ended, record.open(), site.unrecorded(&record), record.abandoned.len()), (Outcome::Refused(lost().refusal()), None, Vec::new(), 1));
    Ok(())
}

// --- [TIME]

#[rstest]
#[case::without_a_limit(None, None)]
#[case::longer_than_the_wait(Some(60), None)]
#[case::shorter_than_the_wait(Some(25), Some(20))]
#[case::no_patience(Some(0), Some(0))]
#[tokio::test(start_paused = true)]
async fn a_wait_beyond_the_patience_of_a_run_leaves_its_request_for_the_next_one(#[case] patience: Option<u64>, #[case] given_up: Option<u64>) -> Result<(), StateFailure> {
    let (site, began) = (serving().await?, Instant::now());
    let site = Site { healthy: began + Duration::from_secs(45), patience: patience.map(Duration::from_secs), ..site };
    let change = site.change(Replacement { size: 2, .. }).await?;
    let ended = (site.perform(&change).await?, began.elapsed().as_secs());
    assert_eq!(ended, given_up.map_or((Outcome::Completed, 45), |after| (awaiting(HEALTH), after)));
    let waiting = site.record().await?.open().and_then(Request::waiting);
    assert_eq!(waiting.map(|waiting| waiting.awaited), given_up.map(|_| Awaited::After), "the next run looks again");
    sleep(Duration::from_secs(45)).await;
    assert_eq!((site.perform(&change).await?, site.servers.observed()), (Outcome::Completed, vec![Server { size: 2, .. }]));
    Ok(())
}

#[rstest]
#[case::each_command_within_it_and_a_long_wait(vec![Answer::After(Duration::from_secs(10)); 4], 30, Outcome::Completed, &[2])]
#[case::a_check_beyond_it(vec![], 120, Outcome::Pending(Pending::Expired), &[1])]
#[case::an_order_beyond_it(vec![Answer::After(Duration::from_secs(90))], 0, Outcome::Pending(Pending::Expired), &[1, 1])]
#[tokio::test(start_paused = true)]
async fn the_time_limit_of_a_change_counts_for_each_command(#[case] answers: Vec<Answer>, #[case] check: u64, #[case] expected: Outcome, #[case] sizes: &[u32]) -> Result<(), StateFailure> {
    let site = serving().await?;
    let site = Site { healthy: site.healthy + 10 * MINUTE, ..site };
    site.servers.answer(answers);
    let change = site.change(Replacement { size: 2, check: Some(Duration::from_secs(check)), .. }).await?;
    let limited = Change { within: Some(MINUTE), ..change.clone() };
    let servers = |site: &Site| site.servers.observed().into_iter().map(|server| server.size).collect::<Vec<_>>();
    assert_eq!((site.perform(&limited).await?, servers(&site)), (expected, sizes.to_vec()));
    assert_eq!((site.perform(&change).await?, servers(&site)), (Outcome::Completed, vec![2]));
    Ok(())
}
