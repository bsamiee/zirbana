use core::assert_matches;
use core::cell::{Cell, RefCell};
use core::time::Duration;

use futures::future::OptionFuture;
use tokio::{sync::Notify, time::sleep};
use zirbana_jobs::{DeadLetterCause, Delivery, JobsError, Outcome, SignalResult, StepError};
use zirbana_jobs_tests::Failed;

use crate::{ONE_SLOT, queued_job, seconds, worker_config};

// --- [TESTS] ---------------------------------------------------------------------------

// --- [REPLAY]

#[tokio::test(start_paused = true)]
async fn retries_and_suspensions_reuse_step_results_and_keys() -> Result<(), Failed> {
    let (queue, _) = queued_job()?;
    let (stop, effects, keys, paid) = (Notify::new(), Cell::new(0), RefCell::new(Vec::new()), RefCell::new(None));
    let workflow = async |delivery: &Delivery<'_>| -> Result<Outcome, JobsError> {
        keys.borrow_mut().push(delivery.idempotency_key("charge"));
        let charge = async || Ok::<_, JobsError>(effects.replace(effects.get() + 1) + 41);
        let receipt = delivery.step("charge", charge).await?;
        if delivery.envelope().lease.attempt.get() == 1 {
            return Ok(Outcome::Retry { delay: None, reason: None });
        }
        match delivery.sleep(Duration::from_secs(30)).await? {
            false => _ = queue.signal("paid".to_owned(), &"in full")?,
            true if let Some(SignalResult::Signal(payment)) = delivery.wait("paid", seconds(3_600)).await? => *paid.borrow_mut() = Some((receipt, payment.get().to_owned())),
            true => {}
        }
        Ok(Outcome::Completed)
    };
    let run = queue.worker(worker_config()).run(ONE_SLOT, stop.notified(), async |delivery| {
        let outcome = workflow(delivery).await;
        paid.borrow().is_some().then(|| stop.notify_one());
        outcome.unwrap_or_else(|error| Outcome::Failed { reason: Some(error.to_string()) })
    });
    run.await?;
    assert_eq!((effects.get(), paid.into_inner()), (1, Some((41, r#""in full""#.to_owned()))), "one charge, whose receipt outlives every later attempt");
    assert_matches!(keys.into_inner().as_slice(), [first, retry, resumed] if first == retry && retry == resumed, "idempotency keys across attempts");
    assert!(queue.dead_letters().is_empty(), "{:?}", queue.dead_letters());
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn parallel_and_nested_steps_replay_their_own_results() -> Result<(), Failed> {
    let (queue, _) = queued_job()?;
    let (stop, effects, read) = (Notify::new(), RefCell::new(Vec::new()), RefCell::new(Vec::new()));
    let workflow = async |delivery: &Delivery<'_>| -> Result<(), JobsError> {
        let attempt = delivery.envelope().lease.attempt.get();
        let mail = async |to: u64, fails: bool| {
            let effect = async || {
                sleep(Duration::from_secs(3 - to)).await;
                effects.borrow_mut().push((attempt, format!("mail {to}")));
                if fails { Err(JobsError::UnsupportedOperation { operation: "reach the mail server" }) } else { Ok(to) }
            };
            delivery.step("mail", effect).await
        };
        let pack = delivery.step("pack", async || {
            let label = delivery.step("label", async || Ok::<_, JobsError>(7)).await?;
            effects.borrow_mut().push((attempt, format!("pack {label}")));
            Ok::<_, JobsError>(label + 1)
        });
        let (first, second, packed) = tokio::join!(mail(1, attempt == 1), mail(2, false), pack);
        read.borrow_mut().push((attempt, second?, packed?));
        let last = (attempt, first?, mail(3, false).await?);
        read.borrow_mut().push(last);
        Ok(())
    };
    let run = queue.worker(worker_config()).run(ONE_SLOT, stop.notified(), async |delivery| workflow(delivery).await.inspect(|()| stop.notify_one()));
    run.await?;
    let performed = [(1, "pack 7"), (1, "mail 2"), (1, "mail 1"), (2, "mail 1"), (2, "mail 3")].map(|(attempt, effect)| (attempt, effect.to_owned()));
    assert_eq!((effects.into_inner(), read.into_inner()), (performed.to_vec(), vec![(1, 2, 8), (2, 2, 8), (2, 1, 3)]), "each effect once, but the failed one, and what its call read");
    assert!(queue.dead_letters().is_empty(), "{:?}", queue.dead_letters());
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn skipping_a_recorded_step_causes_divergence() -> Result<(), Failed> {
    let (queue, id) = queued_job()?;
    let stop = Notify::new();
    let run = queue.worker(worker_config()).run(ONE_SLOT, stop.notified(), async |delivery| {
        let record = async |name: &str| delivery.step(name, async || Ok::<_, JobsError>(1)).await.map(drop);
        if delivery.envelope().lease.attempt.get() == 1 {
            let _recorded = tokio::join!(record("charge"), record("mail"));
            return Outcome::Retry { delay: None, reason: None };
        }
        let _charged = record("charge").await;
        stop.notify_one();
        Outcome::Completed
    });
    run.await?;
    assert_eq!(queue.dead_letters().iter().map(|letter| (letter.id, letter.cause)).collect::<Vec<_>>(), [(id, DeadLetterCause::Diverged)]);
    Ok(())
}

// --- [STEP_FAILURES]

#[tokio::test(start_paused = true)]
async fn failed_steps_block_later_calls_until_retry() -> Result<(), Failed> {
    let (queue, _) = queued_job()?;
    let (stop, seen) = (Notify::new(), RefCell::new(Vec::new()));
    let run = queue.worker(worker_config()).run(ONE_SLOT, stop.notified(), async |delivery| {
        let attempt = delivery.envelope().lease.attempt.get();
        let mail = async |to: u32| {
            let effect = async || if (attempt, to) == (1, 1) { Err(JobsError::UnsupportedOperation { operation: "reach the mail server" }) } else { Ok(to) };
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
    assert_eq!((seen.into_inner(), queue.dead_letters().len()), (attempts, 0), "what each attempt read of both mails, and whether its sleep and its second mail were refused");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn sleep_waits_for_parallel_steps_and_fails_inside_a_step() -> Result<(), Failed> {
    let (queue, _) = queued_job()?;
    let (stop, seen, effects) = (Notify::new(), RefCell::new(Vec::new()), RefCell::new(Vec::new()));
    let run = queue.worker(worker_config()).run(ONE_SLOT, stop.notified(), async |delivery| {
        let charging = delivery.step("charge", async || {
            let paused = delivery.sleep(Duration::from_secs(1)).await;
            sleep(Duration::from_secs(3)).await;
            effects.borrow_mut().push(matches!(paused, Err(JobsError::PauseInStep { step, .. }) if step == "charge"));
            Ok::<_, JobsError>(41)
        });
        let (charged, woke) = tokio::join!(charging, delivery.sleep(Duration::from_secs(30)));
        let woke = woke.ok();
        seen.borrow_mut().push((charged.ok(), woke));
        (woke == Some(true)).then(|| stop.notify_one());
        Outcome::Completed
    });
    run.await?;
    assert_eq!(seen.into_inner(), [(Some(41), Some(false)), (Some(41), Some(true))], "the charge and the sleep of each run");
    assert_eq!((effects.into_inner(), queue.dead_letters().len()), (vec![true], 0), "one whole effect, whose own sleep was refused");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn ignored_inner_failures_abort_the_outer_step() -> Result<(), Failed> {
    let (queue, _) = queued_job()?;
    let (stop, seen) = (Notify::new(), RefCell::new(Vec::new()));
    let run = queue.worker(worker_config()).run(ONE_SLOT, stop.notified(), async |delivery| {
        let attempt = delivery.envelope().lease.attempt.get();
        let packed = delivery.step("pack", async || {
            let label = async || if attempt == 1 { Err(JobsError::UnsupportedOperation { operation: "print" }) } else { Ok(7) };
            drop(delivery.step("label", label).await);
            Ok::<_, JobsError>(8)
        });
        let packed = packed.await;
        let refused = matches!(&packed, Err(StepError::Worker(JobsError::UnfinishedStep { step, .. })) if step == "label");
        seen.borrow_mut().push((packed.ok(), refused));
        (attempt > 1).then(|| stop.notify_one());
        Outcome::Completed
    });
    run.await?;
    assert_eq!((seen.into_inner(), queue.dead_letters().len()), (vec![(None, true), (Some(8), false)], 0), "the outer step of each attempt");
    Ok(())
}
