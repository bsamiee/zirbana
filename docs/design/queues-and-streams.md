# Work, queues and streams

## What owns a delivery

A queue gives one worker a lease on a job. A stream retains ordered records and tracks a consumer's position. A task performs work inside an application. A supervised process can run that application, but the supervisor cannot decide whether the work committed.

The Rust worker can run independently of a deployment. It supplies an in-memory implementation and PostgreSQL operations. The memory store shares the worker's delivery decisions. It loses its contents when the process exits. PostgreSQL supplies the durable work schema, database clock, transactions and session ownership.

A private queue belongs to its declaring app. A shared queue has a name, a single receiving owner and zero or more senders. The receiver selects the database when there is more than one candidate. An independent queue can have its own database. A stream has its own retained history. Identify the owner by its declaration so adding another key cannot silently move stored work.

## Sending and settling

1. Put the send in the same database transaction as the application change that creates it whenever they share a database. An aborted transaction publishes neither. A send to a different database needs a durable source record and a mover. It cannot join two unrelated commits.
2. Count pending deliveries against the worker's available slots. Claim work with a lease and an attempt identity. A renewal or completion from a former attempt cannot settle a later one. Keep renewal and settlement results associated with the original deliveries when one row is busy.
3. Record completion, retry or terminal failure. A database result can join the handler's transaction only at its home database. External effects require a stable idempotency key or another way to recover an ambiguous response.
4. Record durable steps by their identity and result. Replaying completed steps must preserve their order and detect incompatible handler changes. A schedule identifies each occurrence by its due time. Re-entering the scheduler must not duplicate the occurrence.
5. Stop accepting work during shutdown. Finish or release held deliveries within the available grace and lease periods. A stalled store cannot keep the worker alive indefinitely. An unsettled delivery may be redelivered.

Sender, receiver and mover roles have different rights. Bound sender clients by process replicas and pool size. Limit batches by the store's working memory and the runtime's admission capacity. A successful connection alone cannot prove that a role can write to its intended queue.

## What remains

Prove each sending and receiving database independently when one app owns multiple databases. Preserve explicit sender selection and avoid granting an unrelated database the same rights. Complete cross-machine movers, stream partition ownership, replay windows, consumer lag, dead-letter inspection and replay, fair admission under backlog, and equivalent transaction support for the other runtimes.

A move must account for pending sends, outstanding leases, retry schedules, recorded steps, deduplication identities, stream records and consumer offsets. Quiesce the old writer, copy a consistent position, replay changes and establish the receiver's position before starting it. Retention cannot discard records still needed for recovery. A restored sender can replay an old effect, so the destination's duplicate handling must survive the same failure.
