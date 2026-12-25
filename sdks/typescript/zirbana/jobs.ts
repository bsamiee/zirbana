import { AsyncLocalStorage } from 'node:async_hooks';
import { addAbortListener, once } from 'node:events';
import { format, inspect } from 'node:util';
import type { Duration } from '#definition';
import { Engine } from '#engine';
import { exchange } from '#exchange';
import { protocol } from '#protocol';

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CONNECTIONS]

declare const sent: unique symbol;
declare const received: unique symbol;

/** A queue this app sends to, as its generated reader returns it. `Message` is the type its definition declares, and stands in the type alone. */
export interface QueueProducer<Message = Payload> {
    readonly [sent]?: (message: Message) => void;
    readonly name: string;
    readonly role: 'sender' | 'private';
}

/** A queue this app receives from, as its generated reader returns it. */
export interface QueueReceiver<Message = Payload> {
    readonly [received]?: Message;
    readonly name: string;
    readonly role: 'receiver' | 'private';
    readonly url: string;
    readonly poolUrl: string;
}

/** A stream this app both appends to and reads, as its generated reader returns it. */
export interface Stream<Message = Payload> {
    readonly [sent]?: (message: Message) => void;
    readonly [received]?: Message;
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
export interface Job<Message = Payload> {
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
    readonly payload: Message;
    /** Run the effect and record its result, which every later attempt gets back without running it. An attempt lost before the record runs the effect again. A job cannot pass a step whose effect threw, so return a failure you expect. Steps run side by side under `Promise.all`, and an effect can take steps of its own. */
    step<Result>(name: string, effect: () => Result | PromiseLike<Result>): Promise<Recorded<Result>>;
    /** Suspend the job and free its slot, once the steps called before are recorded. The handler runs again from its start after the duration and then passes this call. The effect of a step can neither sleep nor wait. */
    sleep(duration: Duration): Promise<void>;
    /** Suspend the job as `sleep` does, until `signal` sends this name to its queue, before or after this call, or until the timeout. */
    wait(name: string, options: { readonly timeout: Duration }): Promise<{ readonly signal: unknown } | 'timeout'>;
}

/** `failed` keeps the job as a dead letter, and `retry` attempts it again after the delay or the backoff of the worker. A dead letter shows the reason. */
export type Outcome =
    | 'failed'
    | { readonly failed: { readonly reason?: string | undefined } }
    | { readonly retry: { readonly delay?: Duration | undefined; readonly reason?: string | undefined } };

/** Handles one job. Returning nothing completes it and a throw retries it. The signal aborts with `timeout`, `shutdown`, `lost`, `suspended` or the code of a refused step when the attempt is over. */
export type Handler<Message = Payload> = (job: Job<Message>, signal: AbortSignal) => void | Outcome | Promise<void | Outcome>;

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

interface Delivered extends Pick<Job<never>, 'id' | 'delivery' | 'attempt' | 'position' | 'headers' | 'payload'> {
    readonly enqueued: string;
}

interface Answer {
    readonly delivery: string;
    readonly request: number;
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
    (JSON.parse(JSON.stringify([value], exact), (_key, held: unknown, { source = '' }) => (typeof held === 'number' ? JSON.rawJSON(source) : held)) as [unknown])[0];

const explained = (error: unknown): string => {
    const causes = new Set([error]);
    for (const cause of causes) {
        const inner = Error.isError(cause) ? [...(cause instanceof AggregateError ? cause.errors as unknown[] : []), cause.cause] : [];
        for (const found of inner.filter((given) => given !== undefined)) causes.add(found);
    }
    return Array.from(causes, (cause) => (Error.isError(cause) ? cause.message || cause.name : format(cause))).join(': ');
};

// --- [TELEMETRY]

const load = () => import('@opentelemetry/api').catch((error: unknown) => {
    const cause = explained(error);
    const isAbsent = Error.isError(error) && 'code' in error && String(error.code).endsWith('MODULE_NOT_FOUND') && !cause.includes('@opentelemetry/api/');
    if (!isAbsent) process.emitWarning(`@opentelemetry/api is installed and does not load, so jobs carry no trace: ${cause}`);
    return null;
});

let loaded: ReturnType<typeof load> | undefined;

const telemetry = () => (loaded ??= load());

const traced = async (handler: Handler<never>): Promise<Handler<never>> => {
    const found = await telemetry();
    if (found === null) return handler;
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
export const send = async <Message extends Payload = Payload>(
    transaction: Transaction,
    queue: QueueProducer<Message> | Stream<Message>,
    payload: NoInfer<Message>,
    { key, delay, headers }: SendOptions = {},
): Promise<SendReceipt> => {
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
export const signal = async (transaction: Transaction, queue: QueueProducer<never> | QueueReceiver<unknown>, name: string, payload: Payload = null): Promise<number> =>
    Number(await selected(transaction, 'SELECT jobs.signal($1, $2, $3::text::json)', [queue.name, name, JSON.stringify(payload, exact)]));

// --- [ATTEMPTS]

interface Scope {
    readonly step?: string;
    readonly unfinished: Set<Promise<unknown>>;
    ready: Promise<unknown>;
}

const performing = new AsyncLocalStorage<Scope>();

const settlement = (answer: unknown) => {
    const { failed, retry }: { failed?: { reason?: string }; retry?: { delay?: Duration; reason?: string } } = answer === 'failed' ? { failed: {} } : { ...answer as object };
    return typeof failed === 'object' ? { failed: { reason: failed.reason?.toWellFormed() } }
        : typeof retry === 'object' ? { retry: { delay: retry.delay ?? null, reason: retry.reason?.toWellFormed() } }
        : undefined;
};

const attempted = (queue: string, delivered: Delivered, handler: Handler<never>, write: (message: unknown) => void) => {
    const { headers, payload, ...entry } = { ...delivered, enqueued: new Date(delivered.enqueued) };
    const { id, delivery, attempt } = entry;
    const subject = `Job ${id} attempt ${attempt} of ${queue}`;
    const controller = new AbortController();
    const { signal: over } = controller;
    const { promise: suspended, resolve: suspend } = Promise.withResolvers<void>();
    const replies = new EventTarget();
    const handling: Scope = { unfinished: new Set(), ready: Promise.resolve() };
    let requests = 0;

    const perform = (kind: 'step' | 'sleep' | 'wait', terms: { name: string; timeout?: Duration } | { duration: Duration }, effect: () => unknown): Promise<unknown> => {
        const scope = performing.getStore() ?? handling;
        const isStep = kind === 'step';
        if (!isStep && scope.step !== undefined) return Promise.reject(new TypeError(`The effect of step ${scope.step} asks for ${kind} ${'name' in terms ? terms.name : terms.duration}. Ask for it after the step`));
        requests += 1;
        const request = requests;
        const ask = async (result?: { readonly result: unknown }): Promise<Answer> => {
            write({ [kind]: { delivery, request, ...terms, ...result } });
            const [{ detail }] = await once(replies, String(request), { signal: over }) as [CustomEvent<Answer>];
            return detail;
        };
        const taken = (isStep ? scope.ready : Promise.all(scope.unfinished)).then(async () => {
            over.throwIfAborted();
            const replayed = await ask();
            const { result } = 'result' in replayed ? replayed : await ask({ result: recordable(await effect()) });
            return result;
        });
        scope.unfinished.add(taken);
        if (!isStep) scope.ready = taken;
        void taken.then(() => scope.unfinished.delete(taken), () => { scope.ready = taken; });
        return taken;
    };
    const performed = async <Result>(step: string, effect: () => Result | PromiseLike<Result>) => {
        const scope: Scope = { step, unfinished: new Set(), ready: Promise.resolve() };
        const running = performing.run(scope, () => Promise.try(effect));
        await Promise.allSettled([running]);
        await Promise.allSettled(scope.unfinished);
        await Promise.all([running, ...scope.unfinished]);
        return running;
    };
    const pause = (): Promise<never> => {
        controller.abort('suspended');
        suspend();
        return Promise.withResolvers<never>().promise;
    };
    const methods = {
        step: <Result>(name: string, effect: () => Result | PromiseLike<Result>) => perform('step', { name }, () => performed(name, effect)) as Promise<Recorded<Result>>,
        sleep: async (duration: Duration) => { await perform('sleep', { duration }, pause); },
        wait: (name: string, { timeout }: { readonly timeout: Duration }) => perform('wait', { name, timeout }, pause) as ReturnType<Job['wait']>,
        toJSON: () => entry,
        [inspect.custom]: () => entry,
    };
    const job: Job<never> = Object.assign(Object.create(methods) as typeof methods, entry, { headers, payload });

    const handled = async () => {
        try {
            const outcome = settlement(await handler(job, over));
            if (outcome !== undefined) return outcome;
            await Promise.allSettled(handling.unfinished);
            await Promise.all(handling.unfinished);
            over.throwIfAborted();
            return 'completed';
        } catch (error) {
            if (over.aborted && (error === over.reason || (Error.isError(error) && error.name === 'AbortError'))) return settlement({ retry: {} });
            console.error(`${subject} failed:`, error);
            return settlement({ retry: { reason: explained(error) } });
        }
    };
    const settle = async (): Promise<void> => {
        const outcome = await handled();
        await Promise.allSettled(handling.unfinished);
        write({ complete: { id, delivery, outcome } });
    };
    return {
        settled: Promise.race([suspended, settle()]),
        answer: (detail: Answer): void => { replies.dispatchEvent(new CustomEvent(String(detail.request), { detail })); },
        cancel: (reason: string): void => { controller.abort(reason); },
        refuse: (code: string): void => {
            console.error(`${subject} was refused: ${code}`);
            controller.abort(code);
        },
    };
};

// --- [WORKERS]

const drains = new Set<() => void>();

const listen = (): void => {
    for (const event of ['SIGTERM', 'SIGINT']) {
        process.off(event, drainAll);
        if (drains.size > 0) process.on(event, drainAll);
    }
};

const drainAll = (): void => {
    const asked = [...drains];
    drains.clear();
    listen();
    for (const drain of asked) drain();
};

const signalled = (drain: () => void): Disposable => {
    drains.add(drain);
    listen();
    return {
        [Symbol.dispose]: () => {
            drains.delete(drain);
            listen();
        },
    };
};

const run = async (
    { url, poolUrl, name }: Pick<QueueReceiver, 'url' | 'poolUrl' | 'name'>,
    handler: Handler<never>,
    { engine = new Engine(), signal: stop, slots, grace, ...worker }: WorkOptions,
    group?: object,
): Promise<void> => {
    if (stop?.aborted === true) return;
    const { child, closed, messages, send: write } = await exchange(engine, 'work')
        .catch((cause: unknown) => { throw new Error(`The worker of ${name} could not start: ${explained(cause)}`, { cause }); });
    write({ protocol, source: { url, pool_url: poolUrl, name, group }, slots, worker: { ...worker, grace_period: grace } });

    const drain = (): void => { write('shutdown'); };
    using _stopping = stop === undefined ? signalled(drain) : addAbortListener(stop, drain);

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
    const status = await closed;
    const failure =
        typeof ended === 'object' ? `stopped: ${explained(ended.cause)}`
        : ended === 'lost' ? `exited with ${status} before acknowledging shutdown`
        : child.exitCode === 0 ? undefined : `exited with ${status}`;
    if (failure !== undefined) throw new Error(`The worker of ${name} ${failure}`, typeof ended === 'object' ? ended : undefined);
};

/** Run the handler for each job of a queue, at least once, until a drain, which starts no further job and waits for the running ones. */
export const work = <Message = Payload>(queue: QueueReceiver<Message>, handler: Handler<NoInfer<Message>>, options: WorkOptions = {}): Promise<void> => run(queue, handler, options);

/** Run the handler for each record of a stream, as `work` does for a queue. Workers of one name share the records, and each name gets all of them. */
export const subscribe = <Message = Payload>(stream: Stream<Message>, name: string, handler: Handler<NoInfer<Message>>, { from, ...options }: SubscribeOptions = {}): Promise<void> =>
    run(stream, handler, options, { name: `${stream.app}/${name}`, from: typeof from === 'number' ? { at: from } : from });
