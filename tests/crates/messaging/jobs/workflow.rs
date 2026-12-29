use core::assert_matches;
use core::cell::{Cell, RefCell};
use core::{num::NonZero, time::Duration};

use futures::future::{FutureExt, OptionFuture};
use rstest::rstest;
use tokio::{sync::Notify, time::timeout};
use uuid::Uuid;
use zirbana_jobs::{CancellationReason, DeadLetterCause, Delivery, EffectOutcome, JobsError, Outcome, SignalResult, StepError, WorkerConfig};
use zirbana_jobs_tests::Failed;

use crate::{ONE_SLOT, queued_job, seconds, worker_config};

// --- [TESTS] ---------------------------------------------------------------------------

// --- [REPLAY]

#[tokio::test(start_paused = true)]
async fn retries_and_suspensions_reuse_step_results_and_keys() -> Result<(), Failed> {
    let (queue, _) = queued_job()?;
    let (stop, effects, keys, paid) = (Notify::new(), Cell::new(0), RefCell::new(Vec::new()), RefCell::new(None));
    let workflow = async |delivery: &Delivery| -> Result<Outcome, JobsError> {
        keys.borrow_mut().push(delivery.idempotency_key("charge"));
        let charge = async || Ok::<_, JobsError>(effects.replace(effects.get() + 1) + 41);
        let receipt = delivery.step("charge", charge).await?;
        match delivery.envelope().lease.attempt.get() {
            1 => Ok(Outcome::Retry { delay: None, reason: None }),
            _ if delivery.sleep(Duration::from_secs(30)).await? => {
                if let Some(SignalResult::Signal(payment)) = delivery.wait("paid", seconds(3_600)).await? {
                    *paid.borrow_mut() = Some((receipt, serde_path_to_error::deserialize::<_, i32>(payment.as_ref())?));
                }
                Ok(Outcome::Completed)
            }
            _ => queue.signal("paid".to_owned(), &receipt).map(|_| Outcome::Completed),
        }
    };
    let run = queue.worker(worker_config()).run(ONE_SLOT, stop.notified(), async |delivery| {
        let outcome = workflow(delivery).await;
        paid.borrow().is_some().then(|| stop.notify_one());
        outcome.unwrap_or_else(|error| Outcome::Failed { reason: Some(error.to_string()) })
    });
    timeout(Duration::from_secs(60), run).await??;
    assert_eq!((effects.get(), paid.into_inner()), (1, Some((41, 41))), "one charge, whose receipt outlives every later attempt");
    assert_matches!(keys.into_inner().as_slice(), [first, retry, resumed] if first == retry && retry == resumed, "idempotency keys across attempts");
    assert!(queue.dead_letters(NonZero::<u16>::MAX).is_empty(), "{:?}", queue.dead_letters(NonZero::<u16>::MAX));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_job_that_sleeps_while_its_worker_drains_lets_the_worker_go() -> Result<(), Failed> {
    let (queue, id) = queued_job()?;
    let (started, slept, opened) = (Notify::new(), Cell::new(None), tokio::time::Instant::now());
    let run = queue.worker(worker_config()).run(ONE_SLOT, started.notified(), async |delivery| {
        started.notify_one();
        let ending = delivery.cancelled().await;
        slept.set(Some((ending, delivery.sleep(Duration::from_hours(1)).await.ok())));
        Outcome::Completed
    });
    run.await?;
    assert_eq!((slept.get(), opened.elapsed()), (Some((CancellationReason::Shutdown, Some(false))), Duration::ZERO), "the sleep, and the time until the worker ended");
    assert_eq!(queue.status(id), Some(zirbana_jobs::JobStatus::Pending { leased: false }), "the job the worker left");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn parallel_and_nested_steps_replay_their_own_results() -> Result<(), Failed> {
    let (queue, _) = queued_job()?;
    let (stop, effects, read) = (Notify::new(), RefCell::new(Vec::new()), RefCell::new(Vec::new()));
    let workflow = async |delivery: &Delivery| -> Result<(), JobsError> {
        let (attempt, packed) = (delivery.envelope().lease.attempt.get(), Notify::new());
        let mail = async |to: u64| {
            let effect = async || {
                effects.borrow_mut().push((attempt, to));
                match (attempt, to) {
                    (1, 1) => {
                        packed.notified().await;
                        Err(JobsError::UnsupportedOperation { operation: "reach the mail server" })
                    }
                    _ => Ok(to),
                }
            };
            delivery.step("mail", effect).await
        };
        let pack = delivery.step("pack", async || Ok::<_, JobsError>([mail(7).await?, mail(9).await?])).inspect(|_| packed.notify_one());
        let (first, second, contents) = tokio::join!(biased; mail(1), mail(2), pack);
        let last = OptionFuture::from(first.is_ok().then(|| mail(3))).await.transpose()?;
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
    assert!(queue.dead_letters(NonZero::<u16>::MAX).is_empty(), "{:?}", queue.dead_letters(NonZero::<u16>::MAX));
    Ok(())
}

#[rstest]
#[case::recorded_step(0)]
#[case::failed_parent(1)]
#[case::child_of_failed_step(2)]
#[tokio::test(start_paused = true)]
async fn skipping_a_recorded_step_causes_divergence(#[case] nested_attempts: u32) -> Result<(), Failed> {
    let (queue, id) = queued_job()?;
    let (stop, receipt) = (Notify::new(), Cell::new(None));
    let process = async |delivery: &Delivery| -> Result<(), JobsError> {
        let record = async |name: &str| delivery.step(name, async || Ok::<_, JobsError>(1)).await;
        record("quote").await?;
        let attempt = delivery.envelope().lease.attempt.get();
        let place = async || match attempt {
            1 => {
                receipt.set(Some(record("charge").await?));
                Err(JobsError::UnsupportedOperation { operation: "ship the order" })
            }
            _ => {
                stop.notify_one();
                Ok(())
            }
        };
        if attempt <= nested_attempts { delivery.step("order", place).await.map_err(JobsError::from) } else { place().await }
    };
    let run = queue.worker(worker_config()).run(ONE_SLOT, stop.notified(), process);
    timeout(Duration::from_secs(60), run).await??;
    assert_eq!(receipt.get(), Some(1));
    assert_eq!(queue.dead_letters(NonZero::<u16>::MAX).iter().map(|letter| (letter.id, letter.cause)).collect::<Vec<_>>(), [(id, DeadLetterCause::Diverged)]);
    Ok(())
}

// --- [EFFECTS]

#[rstest]
#[tokio::test(start_paused = true)]
async fn an_ending_attempt_dispatches_no_effect(#[values(CancellationReason::Shutdown, CancellationReason::Timeout)] ending: CancellationReason) -> Result<(), Failed> {
    let (queue, _) = queued_job()?;
    let (stop, observed, dispatched) = (Notify::new(), RefCell::new(None), Cell::new(0));
    let config = WorkerConfig { timeout: (ending == CancellationReason::Timeout).then_some(seconds(1)), ..worker_config() };
    let run = queue.worker(config).run(ONE_SLOT, stop.notified(), async |delivery| {
        (ending == CancellationReason::Shutdown).then(|| stop.notify_one());
        delivery.cancelled().await;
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
    let run = queue.worker(worker_config()).run(ONE_SLOT, stop.notified(), async |delivery| {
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
    let run = queue.worker(worker_config()).run(ONE_SLOT, stop.notified(), async |delivery| {
        let lookup = async |_, _: Option<&str>| {
            assert!(queue.cancel(id), "the job of the lookup is open");
            delivery.cancelled().await;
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
async fn a_parallel_wait_cannot_pass_an_unreadable_receipt() -> Result<(), Failed> {
    let (queue, _) = queued_job()?;
    queue.signal("paid".to_owned(), &true)?;
    let (stop, observed) = (Notify::new(), RefCell::new(None));
    let run = queue.worker(worker_config()).run(ONE_SLOT, stop.notified(), async |delivery| match delivery.envelope().lease.attempt.get() {
        1 => {
            let receipt = delivery.step("charge", async || Ok::<_, JobsError>(41)).await;
            Outcome::Retry { delay: None, reason: receipt.err().map(|error| error.to_string()) }
        }
        _ => {
            let replay = delivery.step("charge", async || Ok::<_, JobsError>(false));
            observed.replace(Some(tokio::join!(biased; replay, delivery.wait("paid", seconds(1)))));
            stop.notify_one();
            Outcome::Completed
        }
    });
    timeout(Duration::from_secs(60), run).await??;
    assert_matches!(observed.into_inner(), Some((Err(StepError::Worker(JobsError::Payload { .. })), Err(JobsError::UnfinishedStep { .. }))));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn unreadable_replayed_charge_blocks_the_parent_and_later_effects() -> Result<(), Failed> {
    let (queue, _) = queued_job()?;
    let (stop, shipped, rejected) = (Notify::new(), RefCell::new(Vec::new()), Cell::new(false));
    let run = queue.worker(worker_config()).run(ONE_SLOT, stop.notified(), async |delivery| {
        let attempt = delivery.envelope().lease.attempt.get();
        let order = delivery
            .step("order", async || match attempt {
                2 => {
                    let read = delivery.step("charge", async || Ok::<_, JobsError>(false)).await;
                    rejected.set(matches!(read, Err(StepError::Worker(JobsError::Payload { .. }))));
                    Ok(0)
                }
                _ => {
                    let receipt = delivery.step("charge", async || Ok::<_, JobsError>(attempt)).await?;
                    (attempt > 1).then_some(receipt).ok_or(JobsError::UnsupportedOperation { operation: "ship" })
                }
            })
            .await;
        let sent = delivery
            .step("ship", async || {
                shipped.borrow_mut().push((attempt, order.ok()));
                Ok::<_, JobsError>(())
            })
            .await;
        sent.is_ok().then(|| stop.notify_one());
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
    let run = queue.worker(worker_config()).run(ONE_SLOT, stop.notified(), async |delivery| {
        let attempt = delivery.envelope().lease.attempt.get();
        let mail = async |to: u32| {
            let effect = async || ((attempt, to) != (1, 1)).then_some(to).ok_or(JobsError::UnsupportedOperation { operation: "reach the mail server" });
            delivery.step("mail", effect).await
        };
        let first = mail(1).await;
        let paused = OptionFuture::from(first.is_err().then(|| delivery.sleep(Duration::from_secs(1)))).await;
        let second = mail(2).await;
        let is_refused = [matches!(paused, Some(Err(JobsError::UnfinishedStep { .. }))), matches!(second, Err(StepError::Worker(JobsError::UnfinishedStep { .. })))];
        seen.borrow_mut().push((attempt, first.ok(), second.ok(), is_refused));
        (attempt > 1).then(|| stop.notify_one());
        Outcome::Completed
    });
    run.await?;
    let attempts = vec![(1, None, None, [true, true]), (2, Some(1), Some(2), [false, false])];
    assert_eq!((seen.into_inner(), queue.dead_letters(NonZero::<u16>::MAX).len()), (attempts, 0), "what each attempt read of both mails, and whether its sleep and its second mail were refused");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn sleep_waits_for_parallel_steps_and_fails_inside_a_step() -> Result<(), Failed> {
    let (queue, _) = queued_job()?;
    let (stop, seen, effects) = (Notify::new(), RefCell::new(Vec::new()), RefCell::new(Vec::new()));
    let run = queue.worker(worker_config()).run(ONE_SLOT, stop.notified(), async |delivery| {
        let charging = delivery.step("charge", async || {
            let paused = delivery.sleep(Duration::from_secs(1)).await;
            effects.borrow_mut().push(matches!(paused, Err(JobsError::PauseInStep { .. })));
            Ok::<_, JobsError>(41)
        });
        let (charged, woke) = tokio::join!(biased; charging, delivery.sleep(Duration::from_secs(30)));
        let woke = woke.ok();
        seen.borrow_mut().push((charged.ok(), woke));
        (woke == Some(true)).then(|| stop.notify_one());
        Outcome::Completed
    });
    run.await?;
    assert_eq!(seen.into_inner(), [(Some(41), Some(false)), (Some(41), Some(true))], "the charge and the sleep of each run");
    assert_eq!((effects.into_inner(), queue.dead_letters(NonZero::<u16>::MAX).len()), (vec![true], 0), "one whole effect, whose own sleep was refused");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn ignored_inner_failures_abort_the_outer_step() -> Result<(), Failed> {
    let (queue, _) = queued_job()?;
    let (stop, seen) = (Notify::new(), RefCell::new(Vec::new()));
    let run = queue.worker(worker_config()).run(ONE_SLOT, stop.notified(), async |delivery| {
        let attempt = delivery.envelope().lease.attempt.get();
        let packed = delivery.step("pack", async || {
            let label = async || (attempt > 1).then_some(7).ok_or(JobsError::UnsupportedOperation { operation: "print" });
            drop(delivery.step("label", label).await);
            Ok::<_, JobsError>(8)
        });
        let packed = packed.await;
        let refused = matches!(&packed, Err(StepError::Worker(JobsError::UnfinishedStep { .. })));
        seen.borrow_mut().push((packed.ok(), refused));
        (attempt > 1).then(|| stop.notify_one());
        Outcome::Completed
    });
    run.await?;
    assert_eq!((seen.into_inner(), queue.dead_letters(NonZero::<u16>::MAX).len()), (vec![(None, true), (Some(8), false)], 0), "the outer step of each attempt");
    Ok(())
}
