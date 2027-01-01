import { addAbortListener } from 'node:events';
import { inspect } from 'node:util';
import { Validator } from 'ata-validator';
import type { MessageSchema, Payload, QueueReceiver, Receiver, Sender, Stream } from '#connections';
import type { Duration } from '#definition';
import {
    type Cancellation, type EffectOutcome, EffectUnknownError, type Events, type Handler, type Job, type Outcome, type Recorded, startAttempt, type SuspendingOperation,
    type Suspension, type Workflow,
} from '#delivery';
import { Engine } from '#engine';
import { encode, exchange, type Written } from '#exchange';
import { EngineError, explain } from '#failure';
import { type Initialize, PROTOCOL } from '#protocol';
import { encodePosition, type Gap, type Keepalive, type RecordOptions, records, type SessionClient, streamCursor, type StreamItem, type StreamRecord } from '#records';
import { loadTracing } from '#telemetry';
import { type BeginTransaction, CommitUnknownError, type IdleClient, selected, type Transaction, type TransactionOf } from '#transaction';

// --- [VALUES] --------------------------------------------------------------------------

/** Lists and records within each other that a worker reads. */
const DEEPEST = 127;

const validators = new WeakMap<MessageSchema<never>, Validator>();

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SENDS]

interface SendOptions {
    /** The receiving queue keeps one job per key until it ends and any keyRetention elapses. A stream orders records of one key. */
    readonly key?: string | undefined;
    readonly keyRetention?: Duration | undefined;
    /** How long the job waits before a worker takes it, such as `1h 30m`, and at least `0s`. A stream takes none. */
    readonly delay?: Duration | undefined;
    /** Time the job has from this send to its completion, over all attempts, delays and pauses. Past it the job is a dead letter with the cause `expired`. A stream takes none. */
    readonly deadline?: Duration | undefined;
    /** Text handed to the handler beside the payload. A header stated here replaces the one of the current trace. */
    readonly headers?: Readonly<Record<string, string>> | undefined;
}

// --- [WORKERS]

interface RetryPolicy {
    /** Attempts before the job becomes a dead letter, 5 unless stated. */
    readonly attempts?: number | undefined;
    /** Delay before the second attempt, which doubles for each further one, `1s` unless stated. */
    readonly initial?: Duration | undefined;
    /** Longest delay between two attempts, `5m` unless stated. */
    readonly cap?: Duration | undefined;
    /** Spread the retries of jobs that failed together. */
    readonly jitter?: boolean | undefined;
}

interface Schedule {
    /** Five fields in UTC, or in a zone after them, such as `0 4 * * * [Europe/Vienna]`. */
    readonly cron: string;
    /** Tells the schedules of one queue apart. A new expression under the same name continues it. */
    readonly name?: string | undefined;
    /** Which times to send a job for after no worker ran, the `newest` unless stated. */
    readonly missed?: 'newest' | 'all' | 'skip' | undefined;
}

interface WorkerOptions {
    /** Runs the worker, the engine of this platform unless stated. */
    readonly engine?: Engine | undefined;
    /** Drains the worker. Without it the first SIGTERM or SIGINT drains, and the next one ends the process. */
    readonly signal?: AbortSignal | undefined;
    /** Handlers that run at once, 1 unless stated. */
    readonly slots?: number | undefined;
    /** Longest time for one attempt, such as `2m`. */
    readonly timeout?: Duration | undefined;
    /** Time a drain leaves to running handlers and a timeout to a cancelled one, `8s` unless stated. */
    readonly gracePeriod?: Duration | undefined;
    readonly retry?: RetryPolicy | undefined;
    /** Release of the handler, which keeps a started workflow on the release that began it while one of its workers runs. */
    readonly version?: string | undefined;
}

interface WorkOptions extends WorkerOptions {
    /** Send a job at each time of a cron expression. Workers that state the same schedule send one between them. */
    readonly schedules?: readonly Schedule[] | undefined;
}

interface SubscribeOptions extends WorkerOptions {
    /** Where a new name begins, at the `start` unless stated. A known name continues where it stopped. */
    readonly from?: 'start' | 'end' | number | bigint | undefined;
}

type Attempt = ReturnType<typeof startAttempt>;

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SENDS]

const compileSchema = (schema: MessageSchema<never>): Validator =>
    new Validator(JSON.parse(encode(schema)) as object, { assertFormat: false, useDefaults: false });

const isWithin = (value: unknown, levels: number): boolean =>
    typeof value !== 'object' || value === null || (levels > 0 && Object.values(value).every((part) => isWithin(part, levels - 1)));

const findMismatch = (schema: MessageSchema<never>, payload: unknown): string | undefined => {
    if (!isWithin(payload, DEEPEST)) return `payload: nests deeper than ${DEEPEST} levels`;
    const [mismatch] = validators.getOrInsertComputed(schema, compileSchema).validate(payload).errors;
    return mismatch && `payload${mismatch.instancePath}: ${mismatch.message} (${mismatch.schemaPath})`;
};

/** Send a job to a queue or a record to a stream in the transaction that records the change, so both commit or neither does. Returns the ID of the job, the record or the outbox entry in this database. A payload that the declared schema does not admit throws a `TypeError` before the transaction sees it. */
const send = async <Message extends Payload = Payload>(
    transaction: Transaction,
    queue: Sender<Message>,
    payload: NoInfer<Message>,
    { key, keyRetention, delay, deadline, headers }: SendOptions = {},
): Promise<string> => {
    const message = encode(payload);
    const mismatch = queue.message && findMismatch(queue.message, JSON.parse(message));
    if (mismatch !== undefined) throw new TypeError(`Cannot send to ${queue.name}: ${mismatch}`);
    const { inject } = await loadTracing();
    return String(await selected(transaction, 'SELECT jobs.send($1, $2::text::json, $3, $4::interval, $5::text::jsonb, $6::interval, $7::interval)::text', [
        queue.name, message, key ?? null, delay ?? null, JSON.stringify({ ...inject(), ...headers }), keyRetention ?? null, deadline ?? null,
    ]));
};

/** Resume the jobs of a queue that wait for this name, now or later, and return how many woke. The first signal of a name stands, and a queue in another database counts none. */
const signal = async (transaction: Transaction, queue: Pick<QueueReceiver, 'name'> & { readonly role: 'private' | 'sender' | 'receiver' }, name: string, payload: Payload = null): Promise<number> =>
    Number(await selected(transaction, 'SELECT jobs.signal($1, $2, $3::text::json)', [queue.name, name, encode(payload)]));

// --- [TERMINATION]

let termination = new AbortController();
let terminable = 0;

const terminate = (): void => {
    process.off('SIGTERM', terminate).off('SIGINT', terminate);
    termination.abort();
};

/** The signal that SIGTERM or SIGINT aborts, for all workers that listen at this time. */
const untilTerminated = (): Disposable & { readonly signal: AbortSignal } => {
    if (terminable === 0) process.on('SIGTERM', terminate).on('SIGINT', terminate);
    terminable += 1;
    return {
        signal: termination.signal,
        [Symbol.dispose]() {
            terminable -= 1;
            if (terminable > 0) return;
            process.off('SIGTERM', terminate).off('SIGINT', terminate);
            termination = new AbortController();
        },
    };
};

// --- [WORKERS]

/** Pass each line of the engine to the attempt it is about. One about a delivery that has settled comes too late and reaches none. */
const createReceiver = (start: (delivered: Events['work']) => Attempt) => {
    const running = new Map<string, Attempt>();
    const events: { readonly [Kind in keyof Events]: (event: Events[Kind]) => void } = {
        work: (delivered) => {
            const attempt = start(delivered);
            running.set(delivered.delivery, attempt);
            void attempt.settled.then(() => running.delete(delivered.delivery));
        },
        answer: (reply) => { running.get(reply.delivery)?.answer(reply); },
        refused: (refusal) => { running.get(refusal.delivery)?.refuse(refusal); },
        cancel: ({ delivery, reason }) => { running.get(delivery)?.cancel(reason); },
        revoke: ({ delivery, reason }) => { running.get(delivery)?.revoke(reason); },
    };
    const receivers = new Map<string, (event: never) => void>(Object.entries(events));
    return {
        receive: (line: unknown): void => {
            const [[kind, event] = ['']] = Object.entries({ ...line as Partial<Events> });
            const receive = receivers.get(kind);
            if (receive === undefined) throw new TypeError(`The engine wrote ${inspect(line)}, which is no line of the worker protocol`);
            receive(event as never);
        },
        end: async (): Promise<void> => {
            for (const attempt of running.values()) attempt.revoke('lost');
            await Promise.all(running.values().map(({ settled }) => settled));
        },
    };
};

const run = async <Message>(
    { url, poolUrl, name, message }: Pick<QueueReceiver, 'url' | 'poolUrl' | 'name' | 'message'>,
    handler: Handler<Message>,
    { engine = new Engine(), signal: stop, slots, gracePeriod, ...worker }: WorkOptions,
    group?: Written<Initialize>['source']['group'],
): Promise<void> => {
    using scope = stop === undefined ? untilTerminated() : { signal: stop, [Symbol.dispose]: () => {} };
    const { signal: draining } = scope;
    if (draining.aborted) return;
    const initialize: Written<Initialize> = {
        protocol: PROTOCOL, slots, source: { url, pool_url: poolUrl, name, group },
        worker: { ...worker, message, grace_period: gracePeriod },
    };
    const opening = encode(initialize);
    const { child, closed, messages, write } = await exchange(engine, 'work')
        .catch((cause: unknown) => { throw new Error(`The worker of ${name} could not start: ${explain(cause)}`, { cause }); });
    child.stdin.write(`${opening}\n`);
    using _stopping = addAbortListener(draining, () => { write('shutdown'); });

    const { follow } = await loadTracing();
    const { receive, end } = createReceiver((delivered) => follow(delivered.headers, () => startAttempt(name, delivered, handler, write)));
    const listen = async (): Promise<boolean> => {
        for await (const line of messages) {
            if (line === 'shutdown') return true;
            receive(line);
        }
        return false;
    };
    const { isDone, fault } = await listen().then((confirmed) => ({ isDone: confirmed, fault: {} }), (cause: unknown) => {
        child.kill('SIGKILL');
        return { isDone: false, fault: { cause } };
    });
    child.stdin.end();
    await end();
    await closed;
    if (!isDone || child.exitCode !== 0) throw new EngineError(`The worker of ${name}`, child, fault);
};

/** Run the handler for each job of a queue, at least once, until a drain, which starts no further job and waits for the running ones. */
const work = <Message = Payload>(queue: Receiver<Message>, handler: Handler<NoInfer<Message>>, options: WorkOptions = {}): Promise<void> => run(queue, handler, options);

/** Run the handler for each record of a stream, as `work` does for a queue. Workers of one name share the records, and each name gets all of them. */
const subscribe = async <Message = Payload>(stream: Stream<Message>, name: string, handler: Handler<NoInfer<Message>>, { from = 'start', ...options }: SubscribeOptions = {}): Promise<void> => {
    await run(stream, handler, options, { name: `${stream.app}/${name}`, from: encodePosition(from) });
};

// --- [EXPORTS] -------------------------------------------------------------------------

export {
    type BeginTransaction, type Cancellation, CommitUnknownError, type EffectOutcome, EffectUnknownError, type Gap, type Handler, type IdleClient, type Job, type Keepalive, type Outcome, type Recorded, type RecordOptions, records,
    type RetryPolicy, type Schedule, send, type SendOptions, type SessionClient, signal, streamCursor, type StreamItem, type StreamRecord, subscribe, type SubscribeOptions, type SuspendingOperation,
    type Suspension, type Transaction, type TransactionOf, work, type WorkerOptions, type Workflow, type WorkOptions,
};
