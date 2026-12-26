import { AsyncLocalStorage } from 'node:async_hooks';
import { createHash } from 'node:crypto';
import { addAbortListener } from 'node:events';
import { format, inspect } from 'node:util';
import type { Duration } from '#definition';
import { Engine } from '#engine';
import { encodeNumber, exchange } from '#exchange';
import { protocol } from '#protocol';
import { type BeginTransaction, CommitUnknownError, selected, type Transaction } from '#transaction';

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

/** What JSON can hold, with `bigint` for integers outside the safe `number` range. */
export type Payload = object | string | number | bigint | boolean | null;

export interface SendOptions {
    /** The receiving queue keeps one job per key until it ends and any keyRetention elapses. A stream orders records of one key. */
    readonly key?: string | undefined;
    readonly keyRetention?: Duration | undefined;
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

export type EffectOutcome<Result> =
    | { readonly result: Result; readonly receipt?: string | undefined }
    | { readonly unknown: true; readonly receipt?: string | undefined };

export class EffectUnknownError extends Error {
    readonly key: string;
    readonly receipt: string | undefined;

    constructor(key: string, receipt?: string, options?: ErrorOptions) {
        super(`The outcome of effect ${key} is unknown${receipt === undefined ? '' : `, receipt ${receipt}`}`, options);
        this.name = 'EffectUnknownError';
        this.key = key;
        this.receipt = receipt;
    }
}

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
    idempotencyKey(name: string): string;
    /** Run the effect and record its result, which every later attempt gets back without running it. An attempt lost before the record runs the effect again. A job cannot pass a step whose effect threw, so return a failure you expect. Steps run side by side under `Promise.all`, and an effect can take steps of its own. */
    step<Result>(name: string, effect: () => Result | PromiseLike<Result>): Promise<Recorded<Result>>;
    stepExternal<Result>(name: string, lookup: (key: string, receipt?: string) => EffectOutcome<Result> | 'absent' | PromiseLike<EffectOutcome<Result> | 'absent'>, effect: (key: string) => EffectOutcome<Result> | PromiseLike<EffectOutcome<Result>>): Promise<Recorded<Result>>;
    stepInTransaction<Result, Connection extends Transaction>(name: string, begin: BeginTransaction<Connection>, effect: (transaction: Connection) => Result | PromiseLike<Result>): Promise<Recorded<Result>>;
    completeInTransaction<Connection extends Transaction>(begin: BeginTransaction<Connection>, effect: (transaction: Connection) => void | PromiseLike<unknown>): Promise<void>;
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

/** Handles one job. Returning nothing completes it and a throw retries it. The signal aborts with `timeout`, `shutdown`, `lost` or `suspended` when the attempt is over. */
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

// --- [PROTOCOL]

interface Delivery<Message> extends Pick<Job<Message>, 'id' | 'delivery' | 'attempt' | 'position' | 'headers' | 'payload'> {
    readonly enqueued: string;
}

interface Answer {
    readonly delivery: string;
    readonly request: number;
    readonly result?: unknown;
    readonly step?: string;
    readonly effect?: { readonly key: string; readonly unknown: boolean; readonly receipt?: string };
    readonly reason?: string;
}

interface WorkerMessage<Message> {
    readonly work?: Delivery<Message>;
    readonly recorded?: Answer;
    readonly cancel?: { readonly delivery: string; readonly reason: string };
    readonly refused?: Answer;
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ENCODING]

const encodeResult = (value: unknown): unknown =>
    (JSON.parse(JSON.stringify([value], encodeNumber), (_key, held: unknown, { source = '' }) => (typeof held === 'number' ? JSON.rawJSON(source) : held)) as [unknown])[0];

const idempotencyKey = (id: string, name: string): string => {
    const digest = createHash('md5').update(`${id}/key:${name}`).digest('hex');
    return [digest.slice(0, 8), digest.slice(8, 12), digest.slice(12, 16), digest.slice(16, 20), digest.slice(20)].join('-');
};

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

const traced = async <Message>(handler: Handler<Message>): Promise<Handler<Message>> => {
    const found = await telemetry();
    if (found === null) return handler;
    const { context, propagation, ROOT_CONTEXT } = found;
    return (job, signal) => {
        const carried = Object.fromEntries(Object.entries(job.headers).map(([name, value]) => [name.toLowerCase(), value]));
        return context.with(propagation.extract(ROOT_CONTEXT, carried), handler, undefined, job, signal);
    };
};

// --- [SENDS]

/** Send a job to a queue or a record to a stream in the transaction that records the change, so both commit or neither does. */
export const send = async <Message extends Payload = Payload>(
    transaction: Transaction,
    queue: QueueProducer<Message> | Stream<Message>,
    payload: NoInfer<Message>,
    { key, keyRetention, delay, headers }: SendOptions = {},
): Promise<SendReceipt> => {
    const message = JSON.stringify(payload, encodeNumber);
    const trace = {};
    const found = await telemetry();
    found?.propagation.inject(found.context.active(), trace);
    const id = await selected(transaction, 'SELECT jobs.send($1, $2::text::json, $3, $4::interval, $5::text::jsonb, $6::interval)::text', [
        queue.name, message, key ?? null, delay ?? null, JSON.stringify({ ...trace, ...headers }), keyRetention ?? null,
    ]);
    return { id: String(id) };
};

/** Resume the jobs of a queue that wait for this name, now or later, and return how many woke. The first signal of a name stands, and a queue in another database counts none. */
export const signal = async (transaction: Transaction, queue: QueueProducer<never> | QueueReceiver<unknown>, name: string, payload: Payload = null): Promise<number> =>
    Number(await selected(transaction, 'SELECT jobs.signal($1, $2, $3::text::json)', [queue.name, name, JSON.stringify(payload, encodeNumber)]));

// --- [ATTEMPTS]

const parentStep = new AsyncLocalStorage<{ delivery: string; request: number }>();

const settlement = (answer: unknown) => {
    const { failed, retry }: { failed?: { reason?: string }; retry?: { delay?: Duration; reason?: string } } = answer === 'failed' ? { failed: {} } : { ...answer as object };
    return typeof failed === 'object' ? { failed: { reason: failed.reason?.toWellFormed() } }
        : typeof retry === 'object' ? { retry: { delay: retry.delay ?? null, reason: retry.reason?.toWellFormed() } }
        : undefined;
};

const startAttempt = <Message>(queue: string, delivered: Delivery<Message>, handler: Handler<Message>, write: (message: unknown) => void) => {
    const { headers, payload, ...entry } = { ...delivered, enqueued: new Date(delivered.enqueued) };
    const { id, delivery, attempt } = entry;
    const controller = new AbortController();
    const pending = new Map<number, PromiseWithResolvers<Answer>>();
    const calls = new Set<Promise<boolean>>();
    const alreadyCompleted = new Error(`Job ${id} already completed`);
    let completion: 'pending' | 'completed' | 'diverged' | undefined;
    let nextRequest = 0;

    const ask = async (kind: 'ask' | 'check' | 'completed', request: number, fields: object = {}): Promise<Answer> => {
        controller.signal.throwIfAborted();
        const reply = Promise.withResolvers<Answer>();
        pending.set(request, reply);
        try {
            write({ [kind]: { delivery, request, ...fields } });
            const answer = await reply.promise;
            controller.signal.throwIfAborted();
            if (answer.reason !== undefined) throw new Error(answer.reason);
            return answer;
        } finally {
            pending.delete(request);
        }
    };

    const track = <Result>(result: Promise<Result>): Promise<Result> => {
        const discard = (): boolean => calls.delete(joined);
        const joined = result.then(discard, discard);
        calls.add(joined);
        return result;
    };

    const transact = async <Connection extends Transaction>(
        begin: BeginTransaction<Connection>, effect: (transaction: Connection) => unknown, step?: { id: string; request: number; follow: () => Promise<Answer> },
    ): Promise<Pick<Answer, 'result'>> => {
        const state = { committing: false };
        let failure: { error: unknown } | undefined;
        try {
            const running = begin(async (transaction) => {
                const execute = (text: string, ...values: string[]) => selected(transaction, text, [id, delivery, ...values], controller.signal);
                await execute('SELECT jobs.open_operation($1::uuid, $2::uuid)');
                controller.signal.throwIfAborted();
                const result = await effect(transaction);
                try {
                    if (step) {
                        await ask('check', ++nextRequest, { within: step.request });
                        await execute('SELECT jobs.finish_step($1::uuid, $2::uuid, $3::uuid, $4::text::jsonb) IS NOT NULL', step.id, JSON.stringify(result ?? null, encodeNumber));
                    } else {
                        const applied = await execute('SELECT jobs.complete($1::uuid, $2::uuid)');
                        if (applied !== true) throw applied === false ? alreadyCompleted : new Error(`No completion result for job ${id}`);
                    }
                } catch (error) {
                    if (Error.isError(error) && 'code' in error && error.code === 'JB004') completion = 'diverged';
                    throw error;
                }
                controller.signal.throwIfAborted();
                state.committing = true;
            });
            running.signal?.(controller.signal);
            await running;
        } catch (error) {
            if (error === alreadyCompleted) return {};
            failure = { error };
        }
        if (!state.committing) throw failure === undefined ? new Error(`Transaction of job ${id} rolled back`) : failure.error;
        if (step === undefined && failure === undefined) return {};
        const answer = await (step?.follow() ?? ask('completed', ++nextRequest)).catch((cause: unknown) => {
            throw failure === undefined ? cause : new CommitUnknownError(id, delivery, { cause: new AggregateError([failure.error, cause]) });
        });
        if (step === undefined ? answer.result === true : 'result' in answer) return answer;
        throw failure === undefined ? new CommitUnknownError(id, delivery) : failure.error;
    };

    const call = <Result>(kind: 'step' | 'sleep' | 'wait', name: string, {
        delay, external, effect,
    }: {
        delay?: Duration;
        external?: true;
        effect?: (opened: Answer, follow: (fields?: { result?: unknown; receipt?: string | undefined }) => Promise<Answer>) => Promise<unknown>;
    } = {}): Promise<Result> => {
        if (completion !== undefined) return Promise.reject(new Error(`Job ${id} already requested completion`));
        const request = ++nextRequest;
        const parent = parentStep.getStore();
        const terms = { within: parent?.delivery === delivery ? parent.request : undefined, operation: { kind, name }, delay, external };
        const follow = (fields = {}) => ask('ask', request, { ...terms, ...fields });
        return track(follow().then((recorded) => {
            controller.signal.throwIfAborted();
            return 'result' in recorded || effect === undefined ? recorded.result : parentStep.run({ delivery, request }, effect, recorded, follow);
        }).catch((error: unknown) => {
            if (!controller.signal.aborted) write({ failed: { delivery, request, reason: explained(error).toWellFormed() } });
            throw error;
        }) as Promise<Result>);
    };
    const methods: Pick<Job, 'idempotencyKey' | 'step' | 'stepExternal' | 'stepInTransaction' | 'completeInTransaction' | 'sleep' | 'wait'> & {
        toJSON(): typeof entry;
        [inspect.custom](): typeof entry;
    } = {
        idempotencyKey: (name) => idempotencyKey(id, name),
        step: (name, effect) => call('step', name, {
            effect: async (_opened, follow) => (await follow({ result: encodeResult(await effect()) })).result,
        }),
        stepExternal: (name, lookup, effect) => call('step', name, {
            external: true,
            effect: async ({ effect: opened }, follow) => {
                if (opened === undefined) throw new Error(`No reservation for step ${name}`);
                const { key } = opened;
                let { receipt } = opened;
                try {
                    const found = opened.unknown ? await lookup(key, receipt) : 'absent';
                    controller.signal.throwIfAborted();
                    const result = found === 'absent' ? await effect(key) : found;
                    receipt = result.receipt ?? receipt;
                    const save = () => result.receipt === undefined || result.receipt === opened.receipt ? undefined : follow({ receipt: result.receipt });
                    if ('result' in result) {
                        let value: unknown;
                        try {
                            value = encodeResult(result.result);
                        } catch (error) {
                            await save();
                            throw error;
                        }
                        return (await follow({ result: value, receipt: result.receipt })).result;
                    }
                    await save();
                } catch (cause) {
                    controller.signal.throwIfAborted();
                    throw new EffectUnknownError(key, receipt, { cause });
                }
                throw new EffectUnknownError(key, receipt);
            },
        }),
        stepInTransaction: (name, begin, effect) => call('step', name, {
            effect: async ({ step, request }, follow) => {
                if (step === undefined) throw new Error(`No transaction identity for step ${name}`);
                return (await transact(begin, effect, { id: step, request, follow })).result;
            },
        }),
        completeInTransaction: (begin, effect) => {
            if (completion !== undefined) return Promise.reject(new Error(`Job ${id} already requested completion`));
            completion = 'pending';
            return track(Promise.try(async () => {
                await ask('check', ++nextRequest);
                await transact(begin, effect);
                completion = 'completed';
            }));
        },
        sleep: async (duration) => { await call('sleep', 'sleep', { delay: duration }); },
        wait: (name, { timeout }) => call('wait', name, { delay: timeout }),
        toJSON: () => entry,
        [inspect.custom]: () => entry,
    };
    const job: Job<Message> = Object.assign(Object.create(methods) as typeof methods, entry, { headers, payload });

    const settle = async (): Promise<void> => {
        const stated = await Promise.try(handler, job, controller.signal).then(settlement, (error: unknown) => {
            if (controller.signal.aborted && (error === controller.signal.reason || (Error.isError(error) && error.name === 'AbortError'))) return settlement({ retry: {} });
            console.error(`Job ${id} attempt ${attempt} of ${queue} failed:`, error);
            return settlement({ retry: { reason: explained(error) } });
        });
        const drain = (): Promise<void> => calls.size === 0 ? Promise.resolve() : Promise.all(calls).then(drain);
        await drain();
        const outcome = completion === 'completed' || completion === 'diverged' ? completion
            : stated ?? (controller.signal.aborted || completion === 'pending' ? settlement({ retry: {} }) : 'completed');
        completion = 'completed';
        write({ complete: { id, delivery, outcome } });
    };
    return {
        settled: settle(),
        answer: (answer: Answer): void => { pending.get(answer.request)?.resolve(answer); },
        cancel: (reason: string): void => {
            controller.abort(reason);
            if (reason !== 'suspended') pending.forEach(({ reject }) => { reject(controller.signal.reason); });
        },
    };
};

// --- [WORKERS]

const drains = new Set<() => void>();

const removeListeners = (): void => { process.off('SIGTERM', drainAll).off('SIGINT', drainAll); };

const drainAll = (): void => {
    const workers = [...drains];
    drains.clear();
    removeListeners();
    for (const drain of workers) drain();
};

const onShutdown = (drain: () => void): Disposable => {
    if (drains.size === 0) process.on('SIGTERM', drainAll).on('SIGINT', drainAll);
    drains.add(drain);
    return {
        [Symbol.dispose]() {
            if (drains.delete(drain) && drains.size === 0) removeListeners();
        },
    };
};

const run = async <Message>(
    { url, poolUrl, name }: Pick<QueueReceiver, 'url' | 'poolUrl' | 'name'>,
    handler: Handler<Message>,
    { engine = new Engine(), signal: stop, slots, grace, ...worker }: WorkOptions,
    group?: object,
): Promise<void> => {
    if (stop?.aborted === true) return;
    const { child, closed, messages, write } = await exchange(engine, 'work')
        .catch((cause: unknown) => { throw new Error(`The worker of ${name} could not start: ${explained(cause)}`, { cause }); });
    write({ protocol, source: { url, pool_url: poolUrl, name, group }, slots, worker: { ...worker, grace_period: grace } });

    const drain = (): void => { write('shutdown'); };
    using _stopping = stop === undefined ? onShutdown(drain) : addAbortListener(stop, drain);

    const running = new Map<string, ReturnType<typeof startAttempt>>();
    const receive = async (): Promise<'shutdown' | 'lost'> => {
        const handle = await traced(handler);
        for await (const message of messages) {
            if (message === 'shutdown') return message;
            const { work: delivered, recorded, refused, cancel } = { ...message as WorkerMessage<Message> };
            const answer = recorded ?? refused;
            if (delivered) {
                const attempt = startAttempt(name, delivered, handle, write);
                running.set(delivered.delivery, attempt);
                void attempt.settled.then(() => running.delete(delivered.delivery));
            } else if (answer) running.get(answer.delivery)?.answer(answer);
            else if (cancel) {
                running.get(cancel.delivery)?.cancel(cancel.reason);
                if (cancel.reason === 'suspended') running.delete(cancel.delivery);
            } else throw new TypeError(`The engine wrote ${inspect(message)}, which is no line of the worker protocol`);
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

// --- [EXPORTS] -------------------------------------------------------------------------

export { type BeginTransaction, CommitUnknownError, type Transaction };
