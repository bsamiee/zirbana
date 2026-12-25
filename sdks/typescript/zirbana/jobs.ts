import { AsyncLocalStorage } from 'node:async_hooks';
import { EventEmitter, addAbortListener, once } from 'node:events';
import { format, inspect } from 'node:util';
import type { Duration } from '#definition';
import { Engine } from '#engine';
import { exchange } from '#exchange';
import { protocol } from '#protocol';

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CONNECTIONS]

/** A queue this app sends to, as its generated reader returns it. */
export interface QueueProducer {
    readonly name: string;
    readonly role: 'sender' | 'private';
}

/** A queue this app receives from, as its generated reader returns it. */
export interface QueueReceiver {
    readonly name: string;
    readonly role: 'receiver' | 'private';
    readonly url: string;
    readonly poolUrl: string;
}

/** A stream this app both appends to and reads, as its generated reader returns it. */
export interface Stream {
    readonly app: string;
    readonly name: string;
    readonly url: string;
    readonly poolUrl: string;
}

// --- [SENDS]

/** The app's open transaction, as Postgres.js (`unsafe`) or as node-postgres and PGlite (`query`) hand it out. Other clients fit with a `query` of one line. */
export type Transaction =
    | { unsafe(text: string, parameters: (string | null)[]): PromiseLike<readonly object[]> }
    | { query(text: string, parameters: (string | null)[]): PromiseLike<{ readonly rows: readonly object[] }> };

/** What JSON can hold, with `bigint` for integers outside the safe `number` range. */
export type Payload = object | string | number | bigint | boolean | null;

export interface SendOptions {
    /** Sends with the key of an unfinished job add nothing and return that job. Records of a stream with one key are handled in order. */
    readonly key?: string | undefined;
    /** How long the job waits before a worker takes it, such as `1h 30m`, and at least `0s`. A stream takes none. */
    readonly delay?: Duration | undefined;
    /** Text handed to the handler beside the payload. A header stated here replaces the one of the current trace. */
    readonly headers?: Readonly<Record<string, string>> | undefined;
}

export interface SendReceipt {
    /** The job, record or outbox entry in the sending database. */
    readonly id: string;
}

// --- [DELIVERIES]

/** What JSON makes of a value: a `Date` its text, nothing `null`, a small `bigint` a `number`. */
export type Recorded<Value> =
    Value extends undefined | void ? null
    : Value extends bigint ? bigint | number
    : Value extends { toJSON(...given: never): infer Encoded } ? Recorded<Encoded>
    : Value extends readonly unknown[] ? { [Index in keyof Value]: Recorded<Value[Index]> }
    : Value extends object ? { [Key in keyof Value]: Recorded<Exclude<Value[Key], undefined>> | Extract<Value[Key], undefined> }
    : Value;

/** One attempt at a job of a queue or a record of a stream. Its log form leaves out the headers and the payload. */
export interface Job {
    /** Stays the same on every attempt, so it can make an outside effect safe to repeat. */
    readonly id: string;
    /** Names this attempt alone. */
    readonly delivery: string;
    /** Counts from 1. */
    readonly attempt: number;
    readonly enqueued: Date;
    /** Place of a record in its stream. */
    readonly position?: number;
    /** What the sender stated, and `schedule` with the name of the schedule that sent the job. */
    readonly headers: Readonly<Record<string, string>>;
    readonly payload: unknown;
    /** Run the effect and record its result, which every later attempt gets back without running it. An attempt lost before the record runs the effect again. A job cannot pass a step whose effect threw, so return a failure you expect. */
    step<Result>(name: string, effect: () => Result | PromiseLike<Result>): Promise<Recorded<Result>>;
    /** Suspend the job and free its slot. The handler runs again from its start after the duration and then passes this call. */
    sleep(duration: Duration): Promise<void>;
    /** Suspend the job until `signal` sends this name to its queue, before or after this call, or until the timeout. */
    wait(name: string, options: { readonly timeout: Duration }): Promise<{ readonly signal: unknown } | 'timeout'>;
}

/** `failed` keeps the job as a dead letter, and `retry` attempts it again after the delay or the backoff of the worker. A dead letter shows the reason. */
export type Outcome =
    | 'failed'
    | { readonly failed: { readonly reason?: string | undefined } }
    | { readonly retry: { readonly delay?: Duration | undefined; readonly reason?: string | undefined } };

/** Handles one job. Returning nothing completes it and a throw retries it. The signal aborts with `timeout`, `shutdown`, `lost`, `suspended` or the code of a refused step when the attempt is over. */
export type Handler = (job: Job, signal: AbortSignal) => void | Outcome | Promise<void | Outcome>;

// --- [WORKERS]

export interface RetryPolicy {
    /** Attempts before the job becomes a dead letter, 5 unless stated. */
    readonly attempts?: number | undefined;
    /** Delay before the second attempt, which doubles for each further one, `1s` unless stated. */
    readonly initial?: Duration | undefined;
    /** Longest delay between two attempts, `5m` unless stated. */
    readonly cap?: Duration | undefined;
    /** Spread the retries of jobs that failed together. */
    readonly jitter?: boolean | undefined;
}

export interface Schedule {
    /** Five fields in UTC, or in a zone after them, such as `0 4 * * * [Europe/Vienna]`. */
    readonly cron: string;
    /** Tells the schedules of one queue apart. A new expression under the same name continues it. */
    readonly name?: string | undefined;
    /** Which times to send a job for after no worker ran, the `newest` unless stated. */
    readonly missed?: 'newest' | 'all' | 'skip' | undefined;
}

export interface WorkerOptions {
    /** Runs the worker, the engine of this platform unless stated. */
    readonly engine?: Engine | undefined;
    /** Drains the worker. Without it the first SIGTERM or SIGINT drains, and the next one ends the process. */
    readonly signal?: AbortSignal | undefined;
    /** Handlers that run at once, 1 unless stated. */
    readonly slots?: number | undefined;
    /** Longest time for one attempt, such as `2m`. */
    readonly timeout?: Duration | undefined;
    /** Time a drain leaves to running handlers and a timeout to a cancelled one, `8s` unless stated. */
    readonly grace?: Duration | undefined;
    readonly retry?: RetryPolicy | undefined;
    /** Release of the handler, which keeps a started workflow on the release that began it while one of its workers runs. */
    readonly version?: string | undefined;
}

export interface WorkOptions extends WorkerOptions {
    /** Send a job at each time of a cron expression. Workers that state the same schedule send one between them. */
    readonly schedules?: readonly Schedule[] | undefined;
}

export interface SubscribeOptions extends WorkerOptions {
    /** Where a new name begins, at the `start` unless stated. A known name continues where it stopped. */
    readonly from?: 'start' | 'end' | number | undefined;
}

// --- [LINES]

interface Delivered extends Pick<Job, 'id' | 'delivery' | 'attempt' | 'position' | 'headers' | 'payload'> {
    readonly enqueued: string;
}

interface Answer {
    readonly delivery: string;
    readonly result?: unknown;
}

interface Line {
    readonly work?: Delivered;
    readonly recorded?: Answer;
    readonly cancel?: { readonly delivery: string; readonly reason: string };
    readonly refused?: { readonly delivery: string; readonly code: string };
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ENCODING]

const exact = (_key: string, value: unknown): unknown => {
    if (typeof value === 'number' && !(Number.isInteger(value) ? Number.isSafeInteger(value) : Number.isFinite(value))) {
        throw new RangeError(`JSON cannot hold ${value} exactly. State a finite number, and a bigint outside the safe integers`);
    }
    return typeof value === 'bigint' ? JSON.rawJSON(String(value)) : value;
};

const recordable = (value: unknown): unknown =>
    (JSON.parse(JSON.stringify([value], exact), (_key, held: unknown, { source = '' }) => (typeof held === 'number' ? JSON.rawJSON(source) : held)) as unknown[])[0];

const explained = (error: unknown): string => {
    const causes = new Set([error]);
    for (const cause of causes) {
        const inner = Error.isError(cause) ? [...(cause instanceof AggregateError ? cause.errors as unknown[] : []), cause.cause] : [];
        for (const found of inner.filter((given) => given !== undefined)) causes.add(found);
    }
    return Array.from(causes, (cause) => (Error.isError(cause) ? cause.message || cause.name : format(cause))).join(': ');
};

// --- [TELEMETRY]

const telemetry = () => import('@opentelemetry/api').catch((error: unknown): undefined => {
    if (!(Error.isError(error) && 'code' in error && error.code === 'ERR_MODULE_NOT_FOUND')) throw error;
});

const traced = async (handler: Handler): Promise<Handler> => {
    const found = await telemetry();
    if (found === undefined) return handler;
    const { context, propagation, ROOT_CONTEXT } = found;
    return (job, signal) => {
        const carried = Object.fromEntries(Object.entries(job.headers).map(([name, value]) => [name.toLowerCase(), value]));
        return context.with(propagation.extract(ROOT_CONTEXT, carried), handler, undefined, job, signal);
    };
};

// --- [SENDS]

const selected = async (transaction: Transaction, text: string, parameters: (string | null)[]): Promise<unknown> => {
    const [row = {}] = 'unsafe' in transaction ? await transaction.unsafe(text, parameters) : (await transaction.query(text, parameters)).rows;
    return Object.values(row)[0];
};

/** Send a job to a queue or a record to a stream in the transaction that records the change, so both commit or neither does. */
export const send = async (transaction: Transaction, queue: QueueProducer | Stream, payload: Payload, { key, delay, headers }: SendOptions = {}): Promise<SendReceipt> => {
    const message = JSON.stringify(payload, exact);
    const trace = {};
    const found = await telemetry();
    found?.propagation.inject(found.context.active(), trace);
    const id = await selected(transaction, 'SELECT jobs.send($1, $2::text::json, $3, $4::interval, $5::text::jsonb)::text', [
        queue.name, message, key ?? null, delay ?? null, JSON.stringify({ ...trace, ...headers }),
    ]);
    return { id: String(id) };
};

/** Resume the jobs of a queue that wait for this name, now or later, and return how many woke. The first signal of a name stands, and a queue in another database counts none. */
export const signal = async (transaction: Transaction, queue: QueueProducer | QueueReceiver, name: string, payload: Payload = null): Promise<number> =>
    Number(await selected(transaction, 'SELECT jobs.signal($1, $2, $3::text::json)', [queue.name, name, JSON.stringify(payload, exact)]));

// --- [ATTEMPTS]

const performing = new AsyncLocalStorage<string>();

const worded = <Stated extends { readonly reason?: string | undefined }>(stated: Stated): Stated => ({ ...stated, reason: stated.reason?.toWellFormed() });

const isOutcome = (answer: unknown): answer is Outcome =>
    answer === 'failed' || (typeof answer === 'object' && answer !== null && ['failed', 'retry'].some((key) => typeof (answer as { readonly [name: string]: unknown })[key] === 'object'));

const settlement = (outcome: Outcome | 'completed'): unknown =>
    outcome === 'completed' ? outcome
    : outcome === 'failed' ? { failed: {} }
    : 'failed' in outcome ? { failed: worded(outcome.failed) }
    : { retry: { ...worded(outcome.retry), delay: outcome.retry.delay ?? null } };

const opened = (delivered: Delivered, controller: AbortController, write: (message: unknown) => void) => {
    const { delivery } = delivered;
    const { signal: over } = controller;
    const { promise: suspended, resolve: suspend } = Promise.withResolvers<void>();
    const replies = new EventEmitter<{ recorded: [Answer] }>();
    let turn: Promise<unknown> = Promise.resolve();

    const take = <Result>(name: string, operation: () => Promise<Result>): Promise<Result> => {
        const outer = performing.getStore();
        if (outer !== undefined) return Promise.reject(new TypeError(`The effect of step ${outer} asks for ${name}. Ask for it after the step`));
        const taken = turn.then(() => {
            over.throwIfAborted();
            return operation();
        });
        taken.catch(() => {});
        turn = taken;
        return taken;
    };
    const ask = async (request: object): Promise<Answer> => {
        write(request);
        const [answer] = await once(replies, 'recorded', { signal: over }) as [Answer];
        return answer;
    };
    const pause = (name: string, request: object): Promise<unknown> => take(name, async () => {
        const answer = await ask(request);
        if ('result' in answer) return answer.result;
        controller.abort('suspended');
        suspend();
        return Promise.withResolvers<never>().promise;
    });

    const { headers, payload, ...entry } = { ...delivered, enqueued: new Date(delivered.enqueued) };
    const methods = {
        step: <Result>(name: string, effect: () => Result | PromiseLike<Result>) => take(`step ${name}`, async () => {
            const replayed = await ask({ step: { delivery, name } });
            const { result } = 'result' in replayed ? replayed : await ask({ step: { delivery, name, result: recordable(await performing.run(name, effect)) } });
            return result as Recorded<Result>;
        }),
        sleep: async (duration: Duration) => { await pause('a sleep', { sleep: { delivery, duration } }); },
        wait: (name: string, { timeout }: { readonly timeout: Duration }) => pause(`signal ${name}`, { wait: { delivery, name, timeout } }) as ReturnType<Job['wait']>,
        toJSON: () => entry,
        [inspect.custom]: () => entry,
    };
    const job: Job = Object.assign(Object.create(methods) as typeof methods, entry, { headers, payload });
    return { job, suspended, turns: () => turn, answer: (answer: Answer) => { replies.emit('recorded', answer); } };
};

const attempted = (queue: string, delivered: Delivered, handler: Handler, write: (message: unknown) => void) => {
    const { id, delivery, attempt } = delivered;
    const subject = `Job ${id} attempt ${attempt} of ${queue}`;
    const controller = new AbortController();
    const { signal: over } = controller;
    const { job, suspended, turns, answer } = opened(delivered, controller, write);

    const handled = async (): Promise<Outcome | 'completed'> => {
        try {
            const returned: unknown = await handler(job, over);
            return isOutcome(returned) ? returned : await turns().then(() => (over.aborted ? { retry: {} } : 'completed'));
        } finally {
            await Promise.allSettled([turns()]);
        }
    };
    const failed = (error: unknown): Outcome => {
        if (over.aborted && (error === over.reason || (Error.isError(error) && error.name === 'AbortError'))) return { retry: {} };
        console.error(`${subject} failed:`, error);
        return { retry: { reason: explained(error) } };
    };
    const settle = async (): Promise<void> => {
        const outcome = await Promise.race([suspended, handled().then(settlement).catch((error: unknown) => settlement(failed(error)))]);
        if (outcome !== undefined) write({ complete: { id, delivery, outcome } });
    };
    return {
        settled: settle(),
        answer,
        cancel: (reason: string): void => { controller.abort(reason); },
        refuse: (code: string): void => {
            console.error(`${subject} was refused: ${code}`);
            controller.abort(code);
        },
    };
};

// --- [WORKERS]

const onStop = (stop: AbortSignal | undefined, drain: () => void): Disposable => {
    const listeners = new DisposableStack();
    const stopped = (): void => {
        listeners.dispose();
        drain();
    };
    if (stop !== undefined) listeners.use(addAbortListener(stop, stopped));
    for (const event of stop === undefined ? ['SIGTERM', 'SIGINT'] : []) {
        process.on(event, stopped);
        listeners.defer(() => { process.off(event, stopped); });
    }
    return listeners;
};

const run = async (
    { url, poolUrl, name }: Pick<QueueReceiver, 'url' | 'poolUrl' | 'name'>,
    handler: Handler,
    { engine = new Engine(), signal: stop, slots, grace, ...worker }: WorkOptions,
    group?: object,
): Promise<void> => {
    if (stop?.aborted === true) return;
    const { child, closed, messages, send: write } = exchange(engine, 'work');
    write({ protocol, source: { url, pool_url: poolUrl, name, group }, slots, worker: { ...worker, grace_period: grace } });

    using _stopping = onStop(stop, () => { write('shutdown'); });

    const running = new Map<string, ReturnType<typeof attempted>>();
    const receive = async (): Promise<'shutdown' | 'lost'> => {
        const handle = await traced(handler);
        for await (const message of messages) {
            if (message === 'shutdown') return message;
            const { work: delivered, recorded, cancel, refused } = { ...message as Line };
            if (delivered) {
                const attempt = attempted(name, delivered, handle, write);
                running.set(delivered.delivery, attempt);
                void attempt.settled.then(() => running.delete(delivered.delivery));
            } else if (recorded) running.get(recorded.delivery)?.answer(recorded);
            else if (cancel) running.get(cancel.delivery)?.cancel(cancel.reason);
            else if (refused) running.get(refused.delivery)?.refuse(refused.code);
            else throw new TypeError(`The engine wrote ${inspect(message)}, which is no line of the worker protocol`);
        }
        return 'lost';
    };
    const ended = await receive().catch((cause: unknown) => {
        child.kill('SIGKILL');
        return { cause };
    });
    child.stdin.end();
    running.forEach(({ cancel }) => { cancel(ended === 'shutdown' ? ended : 'lost'); });
    await Promise.all(running.values().map(({ settled }) => settled));
    const status = await closed.catch((cause: unknown) => { throw new Error(`The worker of ${name} could not start`, { cause }); });
    const failure =
        typeof ended === 'object' ? `stopped: ${explained(ended.cause)}`
        : ended === 'lost' ? `exited with ${status ?? 'status 0'} before acknowledging shutdown`
        : status === undefined ? undefined : `exited with ${status}`;
    if (failure !== undefined) throw new Error(`The worker of ${name} ${failure}`, typeof ended === 'object' ? ended : undefined);
};

/** Run the handler for each job of a queue, at least once, until a drain, which starts no further job and waits for the running ones. */
export const work = (queue: QueueReceiver, handler: Handler, options: WorkOptions = {}): Promise<void> => run(queue, handler, options);

/** Run the handler for each record of a stream, as `work` does for a queue. Workers of one name share the records, and each name gets all of them. */
export const subscribe = (stream: Stream, name: string, handler: Handler, { from, ...options }: SubscribeOptions = {}): Promise<void> =>
    run(stream, handler, options, { name: `${stream.app}/${name}`, from: typeof from === 'number' ? { at: from } : from });
