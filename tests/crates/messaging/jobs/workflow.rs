use core::assert_matches;
use core::cell::{Cell, RefCell};
use core::{future::ready, num::NonZero, time::Duration};

use futures::future::OptionFuture;
use rstest::rstest;
use tokio::time::{Instant, sleep, timeout};
use tokio::{select, sync::Notify};
use uuid::Uuid;
use zirbana_faults::cancel_after;
use zirbana_jobs::{CancellationReason, DeadLetterCause, Delivery, EffectOutcome, JobStatus, JobsError, Outcome, Pause, Settlement, SignalResult, StepError, Steps, WorkerConfig};
use zirbana_jobs_tests::{Failed, work};

use crate::{GRACE, ONE_SLOT, queued_job, seconds, worker_config};

// --- [TESTS] ---------------------------------------------------------------------------

// --- [REPLAY]

#[tokio::test(start_paused = true)]
async fn retries_and_suspensions_reuse_step_results_and_keys() -> Result<(), Failed> {
    let (queue, _) = queued_job()?;
    let (stop, effects, keys, paid) = (Notify::new(), Cell::new(0), RefCell::new(Vec::new()), RefCell::new(None));
    let workflow = async |mut delivery: Delivery<'_>| -> Result<Outcome, Outcome> {
        let attempt = delivery.envelope().lease.attempt.get();
        keys.borrow_mut().push(delivery.idempotency_key("charge"));
        let receipt = delivery.step("charge", async |_| Ok::<_, JobsError>(effects.replace(effects.get() + 1) + 41)).await?;
        if attempt == 1 {
            return Ok(Outcome::Retry { delay: None, reason: None });
        }
        queue.signal("paid".to_owned(), &receipt)?;
        let resumed = delivery.sleep(Duration::from_secs(30)).await?;
        let (_paid, payment) = resumed.wait("paid", seconds(3_600)).await?;
        *paid.borrow_mut() = Some((receipt, payment));
        stop.notify_one();
        Ok(Outcome::Completed)
    };
    let run = queue.worker(worker_config()).run(ONE_SLOT, stop.notified(), workflow);
    timeout(Duration::from_secs(60), run).await??;
    assert_eq!(effects.get(), 1, "one charge, whose receipt outlives every later attempt");
    assert_matches!(paid.into_inner(), Some((41, SignalResult::Signal(payment))) if payment.get() == "41");
    assert_matches!(keys.into_inner().as_slice(), [first, retry, resumed] if first == retry && retry == resumed, "idempotency keys across attempts");
    assert!(queue.dead_letters(NonZero::<u16>::MAX.into()).is_empty(), "{:?}", queue.dead_letters(NonZero::<u16>::MAX.into()));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn branches_and_nested_steps_replay_their_own_results() -> Result<(), Failed> {
    let (queue, _) = queued_job()?;
    let (stop, effects, read) = (Notify::new(), RefCell::new(Vec::new()), RefCell::new(Vec::new()));
    let workflow = async |mut delivery: Delivery<'_>| -> Result<(), JobsError> {
        let (attempt, packed) = (delivery.envelope().lease.attempt.get(), Notify::new());
        let mail = async |steps: &mut Steps, to: u64| {
            let effect = async |_: &mut Steps| {
                effects.borrow_mut().push((attempt, to));
                match (attempt, to) {
                    (1, 1) => {
                        packed.notified().await;
                        Err(JobsError::UnsupportedOperation { operation: "reach the mail server" })
                    }
                    _ => Ok(to),
                }
            };
            steps.step("mail", effect).await
        };
        let pack = async |steps: &mut Steps| {
            let contents = steps.step("pack", async |steps| Ok::<_, JobsError>([mail(steps, 7).await?, mail(steps, 9).await?])).await;
            packed.notify_one();
            contents
        };
        let ((first, second), contents) = delivery.join(async |steps| steps.join(async |steps| mail(steps, 1).await, async |steps| mail(steps, 2).await).await, pack).await;
        let last = OptionFuture::from(first.is_ok().then(|| mail(&mut delivery, 3))).await.transpose()?;
        read.borrow_mut().push((first.as_ref().ok().copied(), second?, contents?, last));
        first?;
        Ok(())
    };
    let run = queue.worker(worker_config()).run(ONE_SLOT, stop.notified(), async |delivery| workflow(delivery).await.inspect(|()| stop.notify_one()));
    timeout(Duration::from_secs(60), run).await??;
    let mut sent = effects.into_inner();
    sent.sort_unstable();
    assert_eq!(sent, [(1, 1), (1, 2), (1, 7), (1, 9), (2, 1), (2, 3)]);
    assert_eq!(read.into_inner(), [(None, 2, [7, 9], None), (Some(1), 2, [7, 9], Some(3))]);
    assert!(queue.dead_letters(NonZero::<u16>::MAX.into()).is_empty(), "{:?}", queue.dead_letters(NonZero::<u16>::MAX.into()));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_branch_reads_its_own_steps_whichever_opens_first() -> Result<(), Failed> {
    let (queue, _) = queued_job()?;
    let worker = queue.worker(worker_config());
    let shipped = async |first: u32| {
        let mut delivery = work(&worker).await?;
        let ship = |line: u32| {
            async move |steps: &mut Steps| {
                sleep(Duration::from_millis(u64::from(first.abs_diff(line)))).await;
                steps.step("ship", async |_| Ok::<_, JobsError>(first + line)).await
            }
        };
        let lines = delivery.join_all((0..50).map(ship)).await.into_iter().collect::<Result<Vec<_>, _>>().map_err(JobsError::from)?;
        delivery.complete(Outcome::Retry { delay: None, reason: None }).await?;
        Ok::<_, Failed>(lines)
    };
    let expected = (0..50).collect::<Vec<u32>>();
    assert_eq!([shipped(0).await?, shipped(1_000).await?], [expected.clone(), expected], "the lines as they were shipped, and as a retry reads them that opens them in the opposite order");
    Ok(())
}

#[rstest]
#[case::failed_parent(1)]
#[case::child_of_failed_step(2)]
#[tokio::test(start_paused = true)]
async fn skipping_a_recorded_step_causes_divergence(#[case] nested_attempts: u32) -> Result<(), Failed> {
    let (queue, id) = queued_job()?;
    let (stop, receipt) = (Notify::new(), Cell::new(None));
    let process = async |mut delivery: Delivery<'_>| -> Result<(), JobsError> {
        let attempt = delivery.envelope().lease.attempt.get();
        let place = async |steps: &mut Steps| match attempt {
            1 => {
                receipt.set(Some(steps.step("charge", async |_| Ok::<_, JobsError>(1)).await?));
                Err(JobsError::UnsupportedOperation { operation: "ship the order" })
            }
            _ => {
                stop.notify_one();
                Ok(())
            }
        };
        if attempt <= nested_attempts { delivery.step("order", place).await.map_err(JobsError::from) } else { place(&mut delivery).await }
    };
    let run = queue.worker(worker_config()).run(ONE_SLOT, stop.notified(), process);
    timeout(Duration::from_secs(60), run).await??;
    assert_eq!(receipt.get(), Some(1));
    assert_eq!(queue.dead_letters(NonZero::<u16>::MAX.into()).iter().map(|letter| (letter.id, letter.cause)).collect::<Vec<_>>(), [(id, DeadLetterCause::Diverged)]);
    Ok(())
}

// --- [SUSPENSION]

#[tokio::test(start_paused = true)]
async fn a_job_that_sleeps_while_its_worker_drains_lets_the_worker_go() -> Result<(), Failed> {
    let (queue, id) = queued_job()?;
    let (started, slept, opened) = (Notify::new(), Cell::new(None), Instant::now());
    let run = queue.worker(worker_config()).run(ONE_SLOT, started.notified(), async |delivery| {
        started.notify_one();
        let ending = delivery.cancellation().cancelled().await;
        let suspended = delivery.sleep(Duration::from_hours(1)).await;
        slept.set(Some((ending, matches!(suspended, Err(Pause::Suspended)))));
        suspended.map(drop)
    });
    run.await?;
    assert_eq!((slept.get(), opened.elapsed()), (Some((CancellationReason::Shutdown, true)), Duration::ZERO), "the sleep, and the time until the worker ended");
    assert_eq!(queue.status(id), Some(JobStatus::Pending { leased: false }), "the job the worker left");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_sleep_dropped_before_its_answer_leaves_no_lease_behind_and_is_found_again() -> Result<(), Failed> {
    const NIGHT: Duration = Duration::from_hours(1);
    for polls in 0.. {
        let (queue, id) = queued_job()?;
        let (worker, opened) = (queue.worker(worker_config()), Instant::now());
        let is_answered = cancel_after(polls, work(&worker).await?.sleep(NIGHT)).await.is_some();
        let resumed = work(&queue.worker(worker_config())).await;
        assert!(resumed.is_err(), "{resumed:?} was handed over during the night, after {polls} polls");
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

#[tokio::test(start_paused = true)]
async fn a_handler_that_races_its_sleep_loses_the_delivery_and_not_the_job() -> Result<(), Failed> {
    let (queue, id) = queued_job()?;
    let (stop, attempts) = (Notify::new(), RefCell::new(Vec::new()));
    let opened = Instant::now();
    let run = queue.worker(worker_config()).run(ONE_SLOT, stop.notified(), async |delivery| {
        attempts.borrow_mut().push((delivery.envelope().lease.attempt.get(), opened.elapsed()));
        let is_first = attempts.borrow().len() == 1;
        select! {
            biased;
            resumed = delivery.sleep(seconds(30).get()) => {
                stop.notify_one();
                resumed.map(drop)
            }
            () = ready(()), if is_first => Ok(()),
        }
    });
    timeout(Duration::from_secs(60), run).await??;
    assert_eq!(attempts.into_inner(), [(1, Duration::ZERO), (1, seconds(30).get())], "the attempt and the time of each run");
    assert_matches!(queue.status(id), Some(JobStatus::Completed { .. }));
    Ok(())
}

#[rstest]
#[case::right_after_its_sleep(false, Duration::ZERO)]
#[case::after_its_grace_period(true, GRACE)]
#[tokio::test(start_paused = true)]
async fn a_suspended_handler_that_goes_on_is_dropped(#[case] observes: bool, #[case] after: Duration) -> Result<(), Failed> {
    let (queue, _) = queued_job()?;
    let (worker, opened, was_told) = (queue.worker(worker_config()), Instant::now(), Cell::new(false));
    let handled = work(&worker).await?.handle(async |delivery| {
        let _cancellation = observes.then(|| delivery.cancellation());
        let suspended = delivery.sleep(Duration::from_hours(1)).await;
        was_told.set(matches!(suspended, Err(Pause::Suspended)));
        sleep(Duration::from_mins(5)).await;
    });
    assert_eq!((handled.await?, was_told.get(), opened.elapsed()), (Settlement::Suspended, true, after), "how the delivery ended, whether its handler learned of it, and how long it kept its slot");
    Ok(())
}

#[rstest]
#[case::nobody_answered(false, 1)]
#[case::the_answer_was_there(true, 2)]
#[tokio::test(start_paused = true)]
async fn the_store_decides_how_a_dropped_wait_ends(#[case] is_signalled: bool, #[case] attempt: u32) -> Result<(), Failed> {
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
async fn an_effect_that_fails_for_good_ends_its_job() -> Result<(), Failed> {
    let (queue, id) = queued_job()?;
    let (worker, refused) = (queue.worker(worker_config()), Some("the card was refused".to_owned()));
    let charge = async |mut delivery: Delivery<'_>| -> Result<(), Outcome> { Ok(delivery.step("charge", async |_| Err::<(), _>(Outcome::Failed { reason: refused.clone() })).await?) };
    assert_eq!(work(&worker).await?.handle(charge).await?, Settlement::Recorded);
    assert_matches!(queue.status(id), Some(JobStatus::Failed { cause: DeadLetterCause::Failed, failure, .. }) if failure == refused);
    Ok(())
}

#[rstest]
#[tokio::test(start_paused = true)]
async fn an_ending_attempt_dispatches_no_effect(#[values(CancellationReason::Shutdown, CancellationReason::Timeout)] ending: CancellationReason) -> Result<(), Failed> {
    let (queue, _) = queued_job()?;
    let (stop, observed, dispatched) = (Notify::new(), RefCell::new(None), Cell::new(0));
    let config = WorkerConfig { timeout: (ending == CancellationReason::Timeout).then_some(seconds(1)), ..worker_config() };
    let run = queue.worker(config).run(ONE_SLOT, stop.notified(), async |mut delivery| {
        (ending == CancellationReason::Shutdown).then(|| stop.notify_one());
        delivery.cancellation().cancelled().await;
        let dispatch = async |_| {
            dispatched.update(|count| count + 1);
            Ok::<_, JobsError>(EffectOutcome::<()>::Unknown { receipt: None })
        };
        observed.replace(Some(delivery.step_external("charge", async |_, _: Option<&str>| Ok(EffectOutcome::Absent), dispatch).await));
        stop.notify_one();
        Outcome::Retry { delay: None, reason: None }
    });
    timeout(Duration::from_secs(60), run).await??;
    assert_matches!(observed.into_inner(), Some(Err(StepError::Worker(JobsError::Undispatched { reason, .. }))) if reason == ending);
    assert_eq!(dispatched.get(), 0, "charges sent by an attempt that ends");
    Ok(())
}

#[rstest]
#[case::never_accepted(false, || Err(JobsError::UnsupportedOperation { operation: "reach the supplier" }), &[None])]
#[case::accepted_without_an_answer(true, || Err(JobsError::UnsupportedOperation { operation: "read the answer" }), &[None])]
#[case::accepted_with_a_receipt(true, || Ok(EffectOutcome::Unknown { receipt: Some("r-41".to_owned()) }), &[Some("r-41")])]
#[case::recorded(true, || Ok(EffectOutcome::Applied { result: 41, receipt: None }), &[])]
#[tokio::test(start_paused = true)]
async fn a_retry_looks_a_charge_up_before_it_sends_another(
    #[case] is_accepted: bool,
    #[case] answer: fn() -> Result<EffectOutcome<u32>, JobsError>,
    #[case] receipts: &[Option<&str>],
) -> Result<(), Failed> {
    let (queue, _) = queued_job()?;
    let (stop, charges, lookups, paid) = (Notify::new(), RefCell::new(Vec::new()), RefCell::new(Vec::new()), Cell::new(None));
    let run = queue.worker(worker_config()).run(ONE_SLOT, stop.notified(), async |mut delivery| {
        let is_retry = delivery.envelope().lease.attempt.get() > 1;
        let lookup = async |key: Uuid, receipt: Option<&str>| {
            lookups.borrow_mut().push((key, receipt.map(str::to_owned)));
            Ok(if charges.borrow().contains(&key) { EffectOutcome::Applied { result: 41, receipt: None } } else { EffectOutcome::Absent })
        };
        let dispatch = async |key| {
            (is_accepted || is_retry).then(|| charges.borrow_mut().push(key));
            if is_retry { Ok(EffectOutcome::Applied { result: 41, receipt: None }) } else { answer() }
        };
        let charged = delivery.step_external("charge", lookup, dispatch).await;
        is_retry.then(|| {
            paid.set(charged.ok());
            stop.notify_one();
        });
        Outcome::Retry { delay: None, reason: None }
    });
    timeout(Duration::from_secs(60), run).await??;
    let charges = charges.into_inner();
    let expected = charges.iter().flat_map(|key| receipts.iter().map(|receipt| (*key, receipt.map(str::to_owned)))).collect::<Vec<_>>();
    assert_eq!((charges.len(), paid.get()), (1, Some(41)), "one charge, and what the retry read of it");
    assert_eq!(lookups.into_inner(), expected, "the key and the receipt of each lookup");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_job_cancelled_during_a_lookup_sends_no_other_charge() -> Result<(), Failed> {
    let (queue, id) = queued_job()?;
    let (stop, dispatched) = (Notify::new(), Cell::new(0));
    let run = queue.worker(worker_config()).run(ONE_SLOT, stop.notified(), async |mut delivery| {
        let cancellation = delivery.cancellation();
        let lookup = async |_, _: Option<&str>| {
            assert!(queue.cancel(id), "the job of the lookup is open");
            cancellation.cancelled().await;
            stop.notify_one();
            Ok(EffectOutcome::<()>::Absent)
        };
        let dispatch = async |_| {
            dispatched.update(|count| count + 1);
            Err(JobsError::UnsupportedOperation { operation: "reach the supplier" })
        };
        drop(delivery.step_external("charge", lookup, dispatch).await);
        Outcome::Retry { delay: None, reason: None }
    });
    timeout(Duration::from_secs(60), run).await??;
    assert_eq!(dispatched.get(), 1, "the charge of the first attempt alone");
    Ok(())
}

// --- [STEP_FAILURES]

#[tokio::test(start_paused = true)]
async fn an_unreadable_receipt_blocks_the_parent_and_later_effects() -> Result<(), Failed> {
    let (queue, _) = queued_job()?;
    let (stop, shipped, rejected) = (Notify::new(), RefCell::new(Vec::new()), Cell::new(false));
    let run = queue.worker(worker_config()).run(ONE_SLOT, stop.notified(), async |mut delivery| {
        let attempt = delivery.envelope().lease.attempt.get();
        let order = async |steps: &mut Steps| match attempt {
            2 => {
                let read = steps.step("charge", async |_| Ok::<_, JobsError>(false)).await;
                rejected.set(matches!(read, Err(StepError::Worker(JobsError::Payload { .. }))));
                Ok(0)
            }
            _ => {
                let receipt = steps.step("charge", async |_| Ok::<_, JobsError>(attempt)).await?;
                (attempt > 1).then_some(receipt).ok_or(JobsError::UnsupportedOperation { operation: "ship" })
            }
        };
        let order = delivery.step("order", order).await;
        let ship = async |_: &mut Steps| {
            shipped.borrow_mut().push((attempt, order.ok()));
            Ok::<_, JobsError>(())
        };
        delivery.step("ship", ship).await.is_ok().then(|| stop.notify_one());
        Outcome::Completed
    });
    timeout(Duration::from_secs(60), run).await??;
    assert_eq!((rejected.get(), shipped.into_inner()), (true, vec![(3, Some(1))]), "only a compatible retry can ship the original charge");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn failed_steps_block_later_calls_until_retry() -> Result<(), Failed> {
    let (queue, _) = queued_job()?;
    let (stop, seen) = (Notify::new(), RefCell::new(Vec::new()));
    let run = queue.worker(worker_config()).run(ONE_SLOT, stop.notified(), async |mut delivery| {
        let attempt = delivery.envelope().lease.attempt.get();
        let mail = async |steps: &mut Steps, to: u32| {
            let effect = async |_: &mut Steps| ((attempt, to) != (1, 1)).then_some(to).ok_or(JobsError::UnsupportedOperation { operation: "reach the mail server" });
            steps.step("mail", effect).await
        };
        let first = mail(&mut delivery, 1).await;
        let second = mail(&mut delivery, 2).await;
        let paused = OptionFuture::from(first.is_err().then(|| delivery.sleep(Duration::from_secs(1)))).await;
        let is_refused = [matches!(second, Err(StepError::Worker(JobsError::UnfinishedStep { .. }))), matches!(paused, Some(Err(Pause::Failed(JobsError::UnfinishedStep { .. }))))];
        seen.borrow_mut().push((attempt, first.ok(), second.ok(), is_refused));
        (attempt > 1).then(|| stop.notify_one());
        Outcome::Completed
    });
    run.await?;
    let attempts = vec![(1, None, None, [true, true]), (2, Some(1), Some(2), [false, false])];
    assert_eq!(
        (seen.into_inner(), queue.dead_letters(NonZero::<u16>::MAX.into()).len()),
        (attempts, 0),
        "what each attempt read of both mails, and whether its second mail and its sleep were refused"
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn ignored_inner_failures_abort_the_outer_step() -> Result<(), Failed> {
    let (queue, _) = queued_job()?;
    let (stop, seen) = (Notify::new(), RefCell::new(Vec::new()));
    let run = queue.worker(worker_config()).run(ONE_SLOT, stop.notified(), async |mut delivery| {
        let attempt = delivery.envelope().lease.attempt.get();
        let pack = async |steps: &mut Steps| {
            let label = async |_: &mut Steps| (attempt > 1).then_some(7).ok_or(JobsError::UnsupportedOperation { operation: "print" });
            drop(steps.step("label", label).await);
            Ok::<_, JobsError>(8)
        };
        let packed = delivery.step("pack", pack).await;
        let refused = matches!(&packed, Err(StepError::Worker(JobsError::UnfinishedStep { .. })));
        seen.borrow_mut().push((packed.ok(), refused));
        (attempt > 1).then(|| stop.notify_one());
        Outcome::Completed
    });
    run.await?;
    assert_eq!((seen.into_inner(), queue.dead_letters(NonZero::<u16>::MAX.into()).len()), (vec![(None, true), (Some(8), false)], 0), "the outer step of each attempt");
    Ok(())
}
