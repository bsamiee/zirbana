# Background work

`zirbana-worker` runs background jobs and scheduled work inside a Rust application. Enable `postgres` for durable queues, streams and workflow steps. Enable `schemars` to generate JSON Schema for the worker protocol.

## Run a worker

Open a `Worker` with an `Open` declaration. `Opened::Memory` includes a `MemoryQueue` that accepts application messages through `Send::new`. Memory queues lose their contents when the process exits.

`Worker::run` accepts a concurrency limit, a shutdown grace period and a future that signals shutdown. The callback borrows a delivery containing a typed payload or its decoding error. Use its step, sleep and wait methods to journal work under that delivery’s lease. Return an `Outcome` to complete, retry or fail each delivery. The runner applies the declared retry policy when a handler times out.

```rust
use std::num::NonZeroU16;

use zirbana_worker::protocol::{Outcome, Stop};
use zirbana_worker::worker::Worker;
use zirbana_worker::error::WorkerError;

async fn record(worker: Worker, shutdown: impl Future<Output = ()>) -> Result<(), WorkerError> {
    worker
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

Applications that manage their own execution slots use `Worker::poll`, `Worker::complete` and `Worker::shutdown`. Handle `Cancel` by its delivery identity and build the matching completion from its `Lease`. When a lease expires before completion, the store can deliver the same job again.

Use `MemoryQueue::dead` to inspect failed jobs within the queue's retention window. `MemoryQueue::replay` returns a failed job to the queue with its original identity, recorded steps and a fresh attempt budget. Replay reports `KeyInUse` if a current job occupies the original deduplication key.

## Use PostgreSQL

Install the work schema through `install` on an administration connection. Pass the application's SQLx transaction to `send` when a job must commit with application data. Use `Sender` for independent sends that can share a connection pool.

The `dead` and `replay` functions take a SQLx executor. `dead` reads a bounded batch of retained failures in finishing order. `replay` requeues a failed job from a queue while preserving its journal. A failed stream entry remains available through `dead` for inspection.

Run a `Mover` to append stream entries, transfer work between databases and apply retention. Its transfers use destination receipts to recognize an earlier delivery after an interrupted response.
