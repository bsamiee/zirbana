# [MISUSE]

Mistakes of a handler that the compiler refuses. Each program differs from one that compiles in the line that is the mistake, and passes when the compiler refuses it with the code beside its fence.

## [01]-[DELIVERIES]

Deliveries from `Worker::poll` can move into tasks of their own:

```no_run
# use zirbana_jobs::{Delivery, JobsError, Outcome, Worker};
async fn finish(delivery: Delivery<'_>) -> Result<(), JobsError> { delivery.complete(Outcome::Completed).await }

async fn drain(worker: Worker) -> Result<(), JobsError> {
    while let Some(delivery) = worker.poll(1).await? {
        drop(tokio::spawn(delivery.handle(finish)));
    }
    Ok(())
}
```

One that a handler got cannot leave it, as the job would end while the task goes on:

```compile_fail,E0521
# use zirbana_jobs::{Delivery, JobsError, Outcome};
# async fn finish(delivery: Delivery<'_>) -> Result<(), JobsError> { delivery.complete(Outcome::Completed).await }
async fn receive(delivery: Delivery<'_>) {
    drop(tokio::spawn(finish(delivery)));
}
```

## [02]-[SETTLEMENT]

After a sleep that lost in a `select!`, the store may have suspended the job:

```compile_fail,E0382
# use core::time::Duration;
# use zirbana_jobs::{Delivery, JobsError, Outcome};
async fn remind(mut delivery: Delivery<'_>, paid: impl Future<Output = ()>) -> Result<(), Outcome> {
    tokio::select! {
        resumed = delivery.sleep(Duration::from_hours(1)) => delivery = resumed?,
        () = paid => {}
    }
    Ok(delivery.step("remind", async |_| Ok::<_, JobsError>(())).await?)
}
```

After a completion in a transaction, the job is over:

```compile_fail,E0382
# use zirbana_jobs::{Delivery, StepError};
async fn receive(mut delivery: Delivery<'_>) -> Result<(), StepError<sqlx::Error>> {
    delivery.complete_in_transaction(async |_| Ok::<_, sqlx::Error>(())).await?;
    delivery.step("mail", async |_| Ok::<_, sqlx::Error>(())).await
}
```

## [03]-[STEPS]

Effects cannot suspend the job around them, as their own result would be lost:

```compile_fail,E0505
# use core::time::Duration;
# use zirbana_jobs::{Delivery, JobsError, StepError};
async fn charge(mut delivery: Delivery<'_>) -> Result<(), StepError<JobsError>> {
    let charge = delivery.step("charge", async |_| {
        drop(delivery.sleep(Duration::from_secs(1)).await);
        Ok::<_, JobsError>(())
    });
    charge.await
}
```

Calls to a supplier cannot start steps:

```compile_fail,E0499
# use zirbana_jobs::{Delivery, EffectOutcome, JobsError, StepError};
async fn charge(mut delivery: Delivery<'_>) -> Result<(), StepError<JobsError>> {
    let lookup = async |_, _: Option<&str>| Ok::<_, JobsError>(EffectOutcome::Absent);
    let charge = delivery.step_external("charge", lookup, async |_| {
        delivery.step("label", async |_| Ok::<_, JobsError>(())).await?;
        Ok::<_, JobsError>(EffectOutcome::Applied { result: (), receipt: None })
    });
    charge.await
}
```
