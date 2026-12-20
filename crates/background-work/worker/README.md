# Background work

`zirbana-worker` runs queue jobs and stream consumers inside a Rust application. Memory stores retain work for the life of the process. Enable `postgres` for durable queues, retained streams, transactional workflow steps, and cross-database delivery. Enable `schemars` to describe the pull protocol.

## Run a queue

```rust
use std::num::NonZeroU16;

use zirbana_worker::error::Fault;
use zirbana_worker::protocol::{Outcome, PositiveDuration, Send, Stop};
use zirbana_worker::worker::{Config, MemoryQueue};

async fn record(shutdown: impl Future<Output = ()>) -> Result<(), Fault> {
    let queue = MemoryQueue::new(PositiveDuration::week());
    let _job = queue.send(Send::new(&42_u32)?);
    queue.worker(Config::default())
        .run::<u32>(NonZeroU16::MIN, Stop::default(), shutdown, async |delivery| {
            match &delivery.envelope().payload {
                Ok(value) => {
                    println!("{value}");
                    Outcome::Completed
                }
                Err(_) => Outcome::Failed,
            }
        })
        .await
}
```

The store owns the data. Memory operations run synchronously and return the job identity or observed result directly. Start workers from a Tokio runtime. `Config` controls lease length, poll interval, handler timeout, retry, code version, and the queue schedule. `Cron::in_zone` sets a time zone and `Cron::upcoming` lists successive occurrences. A cron string uses UTC and the default DST rule. An object can set `expression`, `zone`, and `dst`.

`Delivery::step` records a serializable result. It returns application failures and worker faults as separate `StepFailure` cases. Payload decoding identifies the field that failed. Use `idempotency_key` to reconcile external effects. Return from the handler when `sleep` returns false or `wait` returns no result. Replay resumes from the journal. A handler awaiting `cancelled` can clean up after a timeout or shutdown.

Manage execution slots directly through `Worker::poll` and `Worker::complete`. Apply cancellation to the matching delivery. `Worker::close` requests shutdown and waits for the worker to stop.

Use `MemoryStream::append` to publish a `Record` and `MemoryStream::worker` to consume it under a group name. Each group advances independently. Use `seek` on an inactive group to replay retained entries. A delivery holds its payload during the lease, so its failure remains inspectable after the source entry ages out. `observe` reports ready queue jobs, leased work, retained failures, and stream group lag.

## Use PostgreSQL

Install the work schema through `postgres::schema::install`. Use `Postgres::new` with a caller-owned SQLx pool or `Postgres::connect_with` with connection options. Use `Postgres::queue` or `Postgres::stream` to start workers.

Use `postgres::send` or `postgres::send_batch` with a SQLx transaction to publish work together with application writes. `Postgres::send` batches independent sends against the pool. `flush` waits for sends already admitted to that batcher. Enable `with_notifications` with a direct PostgreSQL connection to receive transactional work notifications. A transaction-pooled connection uses polling.

Use `Delivery::step_in` to run database writes and record the result inside a caller-owned transaction. `Delivery::complete_with` fences completion before running application SQL and commits both together using the worker's pool. Sends inside the callback receive deterministic IDs. A lost commit response carries `Fault::CommitUnknown`. Use the delivery identity to reconcile the outcome before repeating external effects.

PostgreSQL stream workers settle each entry immediately by default. `StreamCommit::Windowed` lets a worker include consecutive completions in its next cursor update. A crash before that update can replay the completed entries. Group positions can start at the first retained entry, the current end, or an explicit offset.

Use `postgres::dead` with a limit or `DeadFilter` to inspect retained failures. Replay preserves job identity and journal, resets its attempt count, and reports collisions with active deduplication keys. Use `Postgres::status` and `Postgres::observe` for current evidence.

Run a `Mover` with direct PostgreSQL connection options for cross-database sends, stream intake, and retention. Shutdown stops the next transfer batch and lets active work finish. Destination receipts allow transfer to resume after a lost acknowledgement. Operators can inspect parked conflicts and resolve each by its original outbox identity.
