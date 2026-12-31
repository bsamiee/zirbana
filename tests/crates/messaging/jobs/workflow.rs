use core::assert_matches;
use core::cell::{Cell, RefCell};
use core::{error::Error, future::ready, time::Duration};

use rstest::rstest;
use tokio::select;
use tokio::sync::Notify;
use tokio::time::{Instant, sleep};
use uuid::Uuid;
use zirbana_faults::cancel_after;
use zirbana_jobs::{CancellationReason, DeadLetterCause, Delivery, EffectOutcome, JobStatus, JobsError, Outcome, Pause, Settlement, Steps, WorkerConfig};
use zirbana_jobs_tests::work;

use crate::{GRACE, ONE_SLOT, queued_job, seconds, settle, worker_config};

// --- [FIXTURES] ------------------------------------------------------------------------

const fn unreachable() -> JobsError { JobsError::UnsupportedOperation { operation: "reach the supplier" } }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [REPLAY]

#[tokio::test(start_paused = true)]
async fn a_retry_repeats_the_failed_branch_and_reads_the_steps_beside_and_inside_it() -> Result<(), Box<dyn Error>> {
    let ((queue, id), effects, read) = (queued_job()?, RefCell::new(Vec::new()), RefCell::new(Vec::new()));
    let settling = settle(queue.worker(worker_config()), 2, async |mut delivery| {
        let (attempt, packed) = (delivery.envelope().lease.attempt.get(), Notify::new());
        let mail = async |steps: &mut Steps, to: u64| {
            let effect = async |_: &mut Steps| {
                effects.borrow_mut().push((attempt, to));
                if (attempt, to) == (1, 1) {
                    packed.notified().await;
                    return Err(unreachable());
                }
                Ok(to)
            };
            steps.step("mail", effect).await
        };
        let pack = async |steps: &mut Steps| {
            let contents = steps.step("pack", async |steps| Ok::<_, JobsError>([mail(steps, 7).await?, mail(steps, 9).await?])).await;
            packed.notify_one();
            contents
        };
        let ((first, second), contents) = delivery.join(async |steps| steps.join(async |steps| mail(steps, 1).await, async |steps| mail(steps, 2).await).await, pack).await;
        read.borrow_mut().push((delivery.idempotency_key("mail"), first.as_ref().ok().copied(), second?, contents?));
        first?;
        mail(&mut delivery, 3).await?;
        Ok::<_, JobsError>(())
    });
    settling.await?;
    let mut sent = effects.into_inner();
    sent.sort_unstable();
    assert_eq!(sent, [(1, 1), (1, 2), (1, 7), (1, 9), (2, 1), (2, 3)], "the attempt that sent each mail");
    assert_matches!(read.into_inner().as_slice(), [(key, None, 2, [7, 9]), (again, Some(1), 2, [7, 9])] if key == again, "the idempotency key and the mails that each attempt read");
    assert_matches!(queue.status(id), Some(JobStatus::Completed { .. }));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_branch_reads_its_own_steps_whichever_opens_first() -> Result<(), Box<dyn Error>> {
    let (queue, _) = queued_job()?;
    let worker = queue.worker(worker_config());
    for first in [0, 50] {
        let mut delivery = work(&worker).await?;
        let ship = |line: u64| {
            async move |steps: &mut Steps| {
                sleep(Duration::from_millis(line.abs_diff(first))).await;
                steps.step("ship", async |_| Ok::<_, JobsError>((first, line))).await
            }
        };
        let shipped = delivery.join_all((0..50).map(ship)).await.into_iter().collect::<Result<Vec<_>, _>>().map_err(JobsError::from)?;
        assert_eq!(shipped, (0..50).map(|line| (0, line)).collect::<Vec<_>>(), "the shipments of the first attempt, where line {first} opens first");
        delivery.complete(Outcome::Retry { delay: None, reason: None }).await?;
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn skipping_a_step_recorded_inside_another_causes_divergence() -> Result<(), Box<dyn Error>> {
    let (queue, id) = queued_job()?;
    let settling = settle(queue.worker(worker_config()), 2, async |mut delivery| {
        let attempt = delivery.envelope().lease.attempt.get();
        let ship = async |steps: &mut Steps| {
            if attempt == 1 {
                steps.step("charge", async |_| Ok::<_, JobsError>(1)).await?;
                return Err(unreachable());
            }
            Ok(())
        };
        delivery.step("order", ship).await.map_err(JobsError::from)
    });
    settling.await?;
    assert_matches!(queue.status(id), Some(JobStatus::Failed { cause: DeadLetterCause::Diverged, .. }));
    Ok(())
}

// --- [SUSPENSION]

#[rstest]
#[case::right_after_its_sleep(false, Duration::ZERO)]
#[case::after_its_grace_period(true, GRACE)]
#[tokio::test(start_paused = true)]
async fn a_draining_worker_lets_a_job_sleep_and_drops_the_handler_that_goes_on(#[case] observes: bool, #[case] after: Duration) -> Result<(), Box<dyn Error>> {
    let ((queue, id), opened, was_told) = (queued_job()?, Instant::now(), Cell::new(false));
    let worker = queue.worker(worker_config());
    let delivery = work(&worker).await?;
    worker.shutdown();
    let handling = delivery.handle(async |delivery| {
        let _cancellation = observes.then(|| delivery.cancellation());
        let suspended = delivery.sleep(Duration::from_hours(1)).await;
        was_told.set(matches!(suspended, Err(Pause::Suspended)));
        sleep(Duration::from_mins(5)).await;
    });
    assert_eq!((handling.await?, was_told.get()), (Settlement::Suspended, true), "how the delivery ended, and whether its handler learned of it");
    worker.close().await?;
    assert_eq!((opened.elapsed(), queue.status(id)), (after, Some(JobStatus::Pending { leased: false })), "how long the handler kept its worker, and the job it left");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_sleep_dropped_before_its_answer_is_found_again_in_the_same_attempt() -> Result<(), Box<dyn Error>> {
    const NIGHT: Duration = Duration::from_hours(1);
    for polls in 0.. {
        let ((queue, id), opened) = (queued_job()?, Instant::now());
        let worker = queue.worker(worker_config());
        let is_answered = cancel_after(polls, work(&worker).await?.sleep(NIGHT)).await.is_some();
        let early = work(&queue.worker(worker_config())).await;
        assert!(early.is_err(), "{early:?} was handed over during the night, after {polls} polls");
        assert_eq!(queue.status(id), Some(JobStatus::Pending { leased: false }), "the job during its night, after {polls} polls");
        sleep(NIGHT.saturating_sub(opened.elapsed())).await;
        let resumed = work(&worker).await?.sleep(NIGHT).await?;
        assert_eq!((resumed.envelope().lease.attempt.get(), opened.elapsed()), (1, NIGHT), "the attempt that goes on after the night, after {polls} polls");
        if is_answered {
            break;
        }
    }
    Ok(())
}

#[rstest]
#[case::nobody_answered(false, 1)]
#[case::the_answer_was_there(true, 2)]
#[tokio::test(start_paused = true)]
async fn the_store_decides_how_a_dropped_wait_ends(#[case] is_signalled: bool, #[case] attempt: u32) -> Result<(), Box<dyn Error>> {
    let (queue, _) = queued_job()?;
    let worker = queue.worker(worker_config());
    let delivery = work(&worker).await?;
    let pay = || queue.signal("paid".to_owned(), &41);
    is_signalled.then(pay).transpose()?;
    let handled = delivery.handle(async |delivery| {
        select! {
            biased;
            waited = delivery.wait("paid", seconds(3_600)) => waited.map(drop),
            () = ready(()) => Ok(()),
        }
    });
    match handled.await {
        Ok(ended) => assert_eq!((ended, is_signalled), (Settlement::Suspended, false)),
        Err(refused) => assert_matches!(refused, JobsError::UnfinishedStep { step, .. } if is_signalled && step == "paid"),
    }
    (!is_signalled).then(pay).transpose()?;
    let (resumed, _paid) = work(&worker).await?.wait("paid", seconds(3_600)).await?;
    assert_eq!(resumed.envelope().lease.attempt.get(), attempt, "the attempt that reads the answer");
    Ok(())
}

// --- [EFFECTS]

#[tokio::test(start_paused = true)]
async fn an_effect_that_fails_for_good_ends_its_job() -> Result<(), Box<dyn Error>> {
    let ((queue, id), refused) = (queued_job()?, Some("the card was refused".to_owned()));
    let charge = async |mut delivery: Delivery<'_>| -> Result<(), Outcome> { Ok(delivery.step("charge", async |_| Err::<(), _>(Outcome::Failed { reason: refused.clone() })).await?) };
    settle(queue.worker(worker_config()), 1, charge).await?;
    assert_matches!(queue.status(id), Some(JobStatus::Failed { cause: DeadLetterCause::Failed, failure, .. }) if failure == refused);
    Ok(())
}

#[rstest]
#[case::never_arrived(false)]
#[case::lost_its_answer(true)]
#[tokio::test(start_paused = true)]
async fn a_retry_looks_a_failed_charge_up_and_sends_it_again_only_where_the_supplier_lacks_it(#[case] is_accepted: bool) -> Result<(), Box<dyn Error>> {
    let (queue, _) = queued_job()?;
    let (charges, lookups, paid) = (RefCell::new(Vec::new()), Cell::new(0), Cell::new(None));
    let settling = settle(queue.worker(worker_config()), 2, async |mut delivery| {
        let is_retry = delivery.envelope().lease.attempt.get() > 1;
        let lookup = async |key: Uuid, _: Option<&str>| {
            lookups.update(|count| count + 1);
            Ok(if charges.borrow().contains(&key) { EffectOutcome::Applied { result: 41, receipt: None } } else { EffectOutcome::Absent })
        };
        let dispatch = async |key| {
            (is_accepted || is_retry).then(|| charges.borrow_mut().push(key));
            is_retry.then_some(EffectOutcome::Applied { result: 41, receipt: None }).ok_or_else(unreachable)
        };
        paid.set(delivery.step_external("charge", lookup, dispatch).await.ok());
        Outcome::Retry { delay: None, reason: None }
    });
    settling.await?;
    assert_eq!((charges.into_inner().len(), lookups.get(), paid.get()), (1, 1, Some(41)), "charges at the supplier, lookups, and what the retry read");
    Ok(())
}

#[rstest]
#[tokio::test(start_paused = true)]
async fn an_attempt_that_ends_during_a_lookup_sends_no_other_charge(
    #[values(CancellationReason::Shutdown, CancellationReason::Timeout, CancellationReason::Lost)] ending: CancellationReason,
) -> Result<(), Box<dyn Error>> {
    let ((queue, id), stop) = (queued_job()?, Notify::new());
    let (observed, dispatched) = (Cell::new(None), Cell::new(0));
    let config = WorkerConfig { timeout: (ending == CancellationReason::Timeout).then_some(seconds(1)), ..worker_config() };
    let run = queue.worker(config).run(ONE_SLOT, stop.notified(), async |mut delivery| {
        let cancellation = delivery.cancellation();
        let lookup = async |_, _: Option<&str>| {
            (ending == CancellationReason::Shutdown).then(|| stop.notify_one());
            (ending == CancellationReason::Lost).then(|| assert!(queue.cancel(id), "the job of the lookup is open"));
            observed.set(Some(cancellation.cancelled().await));
            stop.notify_one();
            Ok(EffectOutcome::<()>::Absent)
        };
        let dispatch = async |_| {
            dispatched.update(|count| count + 1);
            Err(unreachable())
        };
        drop(delivery.step_external("charge", lookup, dispatch).await);
        Outcome::Retry { delay: None, reason: None }
    });
    run.await?;
    assert_eq!((observed.get(), dispatched.get()), (Some(ending), 1), "what the lookup of the second attempt learned, and the charges sent");
    Ok(())
}

// --- [STEP_FAILURES]

#[tokio::test(start_paused = true)]
async fn an_attempt_whose_step_failed_cannot_sleep() -> Result<(), Box<dyn Error>> {
    let (queue, _) = queued_job()?;
    let worker = queue.worker(worker_config());
    let mut delivery = work(&worker).await?;
    drop(delivery.step("mail", async |_| Err::<(), _>(unreachable())).await);
    assert_matches!(
        delivery.sleep(Duration::from_secs(1)).await,
        Err(Pause::Failed(JobsError::UnfinishedStep { .. })),
        "a sleep behind a failed step, which would repeat it without counting an attempt"
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn nothing_follows_a_failed_step_until_a_retry_completes_it() -> Result<(), Box<dyn Error>> {
    let ((queue, id), shipped) = (queued_job()?, RefCell::new(Vec::new()));
    let settling = settle(queue.worker(worker_config()), 4, async |mut delivery| {
        let attempt = delivery.envelope().lease.attempt.get();
        let order = async |steps: &mut Steps| match attempt {
            1 => Ok(steps.step("charge", async |_| Err::<u32, _>(unreachable())).await.unwrap_or_default()),
            2 => {
                steps.step("charge", async |_| Ok::<_, JobsError>(41)).await?;
                Err(unreachable())
            }
            3 => Ok(steps.step("charge", async |_| Ok::<_, JobsError>("another type".to_owned())).await.map_or(0, |_| 1)),
            _ => Ok(steps.step("charge", async |_| Ok::<_, JobsError>(0)).await?),
        };
        let ordered = delivery.step("order", order).await;
        let ship = async |_: &mut Steps| {
            shipped.borrow_mut().push((attempt, ordered.ok()));
            Ok::<_, JobsError>(())
        };
        drop(delivery.step("ship", ship).await);
    });
    settling.await?;
    assert_eq!(shipped.into_inner(), [(4, Some(41))], "the attempt that ships, after an ignored failure, one between two steps and a receipt read as another type");
    assert_matches!(queue.status(id), Some(JobStatus::Completed { .. }));
    Ok(())
}
