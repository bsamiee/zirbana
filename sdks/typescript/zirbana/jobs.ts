import { AsyncLocalStorage } from 'node:async_hooks';
import { createHash } from 'node:crypto';
import { addAbortListener } from 'node:events';
import { format, inspect } from 'node:util';
import type { Duration } from '#definition';
import { Engine } from '#engine';
import { encodeNumber, exchange } from '#exchange';
import { protocol } from '#protocol';
import { type BeginTransaction, commit, CommitUnknownError, selected, type Transaction } from '#transaction';

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CONNECTIONS]

declare const sent: unique symbol;
declare const received: unique symbol;

/** A queue this app sends to, as its generated reader returns it. `Message` is the type its definition declares, and stands in the type alone. */
interface QueueProducer<Message = Payload> {
    readonly [sent]?: (message: Message) => void;
    readonly name: string;
    readonly role: 'sender' | 'private';
}

/** A queue this app receives from, as its generated reader returns it. */
interface QueueReceiver<Message = Payload> {
    readonly [received]?: Message;
    readonly name: string;
    readonly role: 'receiver' | 'private';
    readonly url: string;
    readonly poolUrl: string;
}

/** A stream this app both appends to and reads, as its generated reader returns it. */
interface Stream<Message = Payload> {
    readonly [sent]?: (message: Message) => void;
    readonly [received]?: Message;
    readonly app: string;
    readonly name: string;
    readonly url: string;
    readonly poolUrl: string;
}

// --- [SENDS]

/** What JSON can hold, with `bigint` for integers outside the safe `number` range. */
type Payload = object | string | number | bigint | boolean | null;

interface SendOptions {
    /** The receiving queue keeps one job per key until it ends and any keyRetention elapses. A stream orders records of one key. */
    readonly key?: string | undefined;
    readonly keyRetention?: Duration | undefined;
    /** How long the job waits before a worker takes it, such as `1h 30m`, and at least `0s`. A stream takes none. */
    readonly delay?: Duration | undefined;
    /** Text handed to the handler beside the payload. A header stated here replaces the one of the current trace. */
    readonly headers?: Readonly<Record<string, string>> | undefined;
}

interface SendReceipt {
    /** The job, record or outbox entry in the sending database. */
    readonly id: string;
}

// --- [DELIVERIES]

/** What JSON makes of a value: a `Date` its text, nothing `null`, a small `bigint` a `number`. */
type Recorded<Value> =
    Value extends undefined | void ? null
    : Value extends bigint ? bigint | number
    : Value extends { toJSON(...given: never): infer Encoded } ? Recorded<Encoded>
    : Value extends readonly unknown[] ? { [Index in keyof Value]: Recorded<Value[Index]> }
    : Value extends object ? { [Key in keyof Value]: Recorded<Exclude<Value[Key], undefined>> | Extract<Value[Key], undefined> }
    : Value;

type Awaitable<Value> = Value | PromiseLike<Value>;

type EffectOutcome<Result> = { readonly receipt?: string | undefined } & (
    | { readonly result: Result; readonly unknown?: never }
    | { readonly unknown: true; readonly result?: never }
);

class EffectUnknownError extends Error {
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
interface Job<Message = Payload> {
    /** Stays the same on every attempt, so it can make an outside effect safe to repeat. */
    readonly id: string;
    /** Names this attempt alone. */
    readonly delivery: string;
    /** Counts from 1. */
    readonly attempt: number;
    readonly enqueued: Date;
    /** Place of a record in its stream. */
    readonly position?: number | bigint;
    /** What the sender stated, and `schedule` with the name of the schedule that sent the job. */
    readonly headers: Readonly<Record<string, string>>;
    readonly payload: Message;
    idempotencyKey(name: string): string;
    /** Run the effect and record its result, which every later attempt gets back without running it. An attempt lost before the record runs the effect again. A job cannot pass a step whose effect threw, so return a failure you expect. Steps run side by side under `Promise.all`, and an effect can take steps of its own. */
    step<Result>(name: string, effect: () => Awaitable<Result>): Promise<Recorded<Result>>;
    stepExternal<Result>(
        name: string,
        lookup: (key: string, receipt?: string) => Awaitable<EffectOutcome<Result> | 'absent'>,
        effect: (key: string) => Awaitable<EffectOutcome<Result>>,
    ): Promise<Recorded<Result>>;
    stepInTransaction<Result, Connection extends Transaction>(name: string, begin: BeginTransaction<Connection>, effect: (transaction: Connection) => Awaitable<Result>): Promise<Recorded<Result>>;
    completeInTransaction<Connection extends Transaction>(begin: BeginTransaction<Connection>, effect: (transaction: Connection) => void | PromiseLike<unknown>): Promise<void>;
    /** Suspend the job and free its slot, once the steps called before are recorded. The handler runs again from its start after the duration and then passes this call. The effect of a step can neither sleep nor wait. */
    sleep(duration: Duration): Promise<void>;
    /** Suspend the job as `sleep` does, until `signal` sends this name to its queue, before or after this call, or until the timeout. */
    wait(name: string, options: { readonly timeout: Duration }): Promise<{ readonly signal: unknown } | 'timeout'>;
}

/** `failed` keeps the job as a dead letter, and `retry` attempts it again after the delay or the backoff of the worker. A dead letter shows the reason. */
type Outcome =
    | 'failed'
    | { readonly failed: { readonly reason?: string | undefined } }
    | { readonly retry: { readonly delay?: Duration | undefined; readonly reason?: string | undefined } };

/** Handles one job. Returning nothing completes it and a throw retries it. The signal aborts with `timeout`, `shutdown`, `lost` or `suspended` when the attempt is over. */
type Handler<Message = Payload> = (job: Job<Message>, signal: AbortSignal) => void | Outcome | Promise<void | Outcome>;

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
    readonly grace?: Duration | undefined;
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
    readonly from?: 'start' | 'end' | Job['position'];
}

// --- [PROTOCOL]

interface Delivery<Message> extends Pick<Job<Message>, 'id' | 'delivery' | 'attempt' | 'position' | 'headers' | 'payload'> {
    readonly enqueued: string;
}

interface RequestId {
    readonly delivery: string;
    readonly request: number;
}

interface Answer extends RequestId {
    readonly result?: unknown;
    readonly step?: string;
    readonly effect?: { readonly key: string; readonly unknown?: boolean; readonly receipt?: string };
}

interface Refusal extends RequestId {
    readonly reason?: unknown;
}

type Operation =
    | { readonly kind: 'sleep' | 'wait'; readonly delay: Duration }
    | {
        readonly kind: 'step';
        readonly external?: true;
        readonly effect: (
            opened: Answer & { readonly step: string },
            follow: (fields?: { result?: unknown; receipt?: string | undefined }) => Promise<Answer>,
        ) => Promise<unknown>;
    };

interface WorkerMessage<Message> {
    readonly work?: Delivery<Message>;
    readonly recorded?: Answer;
    readonly cancel?: { readonly delivery: string; readonly reason: string };
    readonly refused?: Refusal;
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
const send = async <Message extends Payload = Payload>(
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
const signal = async (transaction: Transaction, queue: QueueProducer<never> | QueueReceiver<unknown>, name: string, payload: Payload = null): Promise<number> =>
    Number(await selected(transaction, 'SELECT jobs.signal($1, $2, $3::text::json)', [queue.name, name, JSON.stringify(payload, encodeNumber)]));

// --- [ATTEMPTS]

const parentStep = new AsyncLocalStorage<RequestId>();

const settlement = (answer: Outcome | void) => {
    if (answer === 'failed') return { failed: {} };
    const { failed, retry } = { failed: undefined, retry: undefined, ...answer };
    return failed ? { failed: { reason: failed.reason?.toWellFormed() } }
        : retry ? { retry: { delay: retry.delay ?? null, reason: retry.reason?.toWellFormed() } }
        : undefined;
};

const startAttempt = <Message>(queue: string, delivered: Delivery<Message>, handler: Handler<Message>, write: (message: unknown) => void, draining: AbortSignal) => {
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
        const failure = await commit(begin, controller.signal, async (transaction, active) => {
            const execute = (text: string, ...values: string[]) => selected(transaction, text, [id, delivery, ...values], active);
            await execute('SELECT jobs.open_operation($1::uuid, $2::uuid)');
            active.throwIfAborted();
            const result = await effect(transaction);
            active.throwIfAborted();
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
        }).catch((error: unknown) => {
            if (error !== alreadyCompleted) throw error;
            return null;
        });
        if (step === undefined && failure === null) return {};
        const answer = await (step?.follow() ?? ask('completed', ++nextRequest)).catch((cause: unknown) => {
            throw failure === null ? cause : new CommitUnknownError(id, delivery, { cause: new AggregateError([failure.error, cause]) });
        });
        if (step === undefined ? answer.result === true : 'result' in answer) return answer;
        throw failure === null ? new CommitUnknownError(id, delivery) : failure.error;
    };

    const call = <Result>(name: string, operation: Operation): Promise<Result> => {
        if (completion !== undefined) return Promise.reject(new Error(`Job ${id} already requested completion`));
        const request = ++nextRequest;
        const identity = { delivery, request };
        const parent = parentStep.getStore();
        const { kind } = operation;
        const terms = kind === 'step' ? { external: operation.external } : { delay: operation.delay };
        const follow = async (fields = {}) => {
            const answer = await ask('ask', request, { within: parent?.delivery === delivery ? parent.request : undefined, operation: { kind, name }, ...terms, ...fields });
            if ('result' in answer && (answer.step !== undefined || answer.effect !== undefined)) throw new TypeError(`A step cannot both open and return a result for ${name}`);
            return answer;
        };
        const perform = async () => {
            const answer = await follow();
            controller.signal.throwIfAborted();
            const result = kind === 'step' && typeof answer.step === 'string'
                ? await parentStep.run(identity, operation.effect, { ...answer, step: answer.step }, follow)
                : answer.result;
            if (result === undefined) throw new TypeError(`Expected a recorded result for ${name}`);
            if (kind === 'sleep' && result !== true) throw new TypeError('A resumed sleep must report success');
            if (kind === 'wait' && result !== 'timeout' && !(typeof result === 'object' && result !== null && 'signal' in result)) {
                throw new TypeError(`Expected a signal or timeout for ${name}`);
            }
            write({ decoded: identity });
            return result as Result;
        };
        return track(perform().catch((error: unknown) => {
            if (!controller.signal.aborted) write({ failed: { ...identity, reason: explained(error).toWellFormed() } });
            throw error;
        }));
    };
    const methods: Omit<Job<Message>, keyof Delivery<Message>> & {
        toJSON(): object;
        [inspect.custom](): typeof entry;
    } = {
        idempotencyKey: (name) => idempotencyKey(id, name),
        step: (name, effect) => call(name, {
            kind: 'step',
            effect: async (_opened, follow) => (await follow({ result: encodeResult(await effect()) })).result,
        }),
        stepExternal: (name, lookup, effect) => call(name, {
            kind: 'step',
            external: true,
            effect: async ({ effect: opened }, follow) => {
                if (typeof opened?.key !== 'string' || !opened.key) throw new TypeError(`No reservation for step ${name}`);
                const { key } = opened;
                let { receipt } = opened;
                let encoding: ErrorOptions | undefined;
                try {
                    let result: EffectOutcome<unknown> | 'absent' = opened.unknown === false && receipt === undefined ? 'absent' : await lookup(key, receipt);
                    if (result === 'absent') {
                        controller.signal.throwIfAborted();
                        draining.throwIfAborted();
                        result = await effect(key);
                    }
                    const supplied: unknown = result.receipt;
                    if (supplied !== undefined && typeof supplied !== 'string') throw new TypeError(`Invalid supplier receipt for step ${name}`);
                    receipt = supplied ?? receipt;
                    let value: unknown;
                    if (result.unknown === undefined && Object.hasOwn(result, 'result')) {
                        try {
                            value = encodeResult(result.result);
                        } catch (cause) {
                            encoding = { cause };
                        }
                    }
                    if (value !== undefined || receipt !== opened.receipt) {
                        const answer = await follow({ result: value, receipt });
                        if ('result' in answer) return answer.result;
                    }
                } catch (cause) {
                    throw new EffectUnknownError(key, receipt, { cause: encoding === undefined ? cause : new AggregateError([encoding.cause, cause]) });
                }
                throw new EffectUnknownError(key, receipt, encoding);
            },
        }),
        stepInTransaction: (name, begin, effect) => call(name, {
            kind: 'step',
            effect: async ({ step, request }, follow) => (await transact(begin, effect, { id: step, request, follow })).result,
        }),
        completeInTransaction: (begin, effect) => {
            if (completion !== undefined) return Promise.reject(new Error(`Job ${id} already requested completion`));
            completion = 'pending';
            const complete = async () => {
                await ask('check', ++nextRequest);
                await transact(begin, effect);
                completion = 'completed';
            };
            return track(complete());
        },
        sleep: async (delay) => { await call('sleep', { kind: 'sleep', delay }); },
        wait: (name, { timeout }) => call(name, { kind: 'wait', delay: timeout }),
        toJSON: () => typeof entry.position === 'bigint' ? { ...entry, position: encodeNumber('position', entry.position) } : entry,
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
        refuse: ({ request, reason }: Refusal): void => {
            pending.get(request)?.reject(typeof reason === 'string' ? new Error(reason) : new TypeError(`Missing reason for refused request ${request}`));
        },
        cancel: (reason: string): void => {
            controller.abort(reason);
            if (reason !== 'suspended') pending.forEach(({ reject }) => { reject(controller.signal.reason); });
        },
    };
};

// --- [WORKERS]

const drains = new Set<AbortController>();
let shuttingDown = false;

const removeListeners = (): void => { process.off('SIGTERM', drainAll).off('SIGINT', drainAll); };

const drainAll = (): void => {
    shuttingDown = true;
    removeListeners();
    drains.forEach((worker) => { worker.abort(); });
};

const onShutdown = () => {
    const worker = new AbortController();
    if (drains.size === 0) process.on('SIGTERM', drainAll).on('SIGINT', drainAll);
    drains.add(worker);
    return {
        signal: worker.signal,
        [Symbol.dispose]() {
            drains.delete(worker);
            if (drains.size === 0) {
                removeListeners();
                shuttingDown = false;
            }
        },
    };
};

const run = async <Message>(
    { url, poolUrl, name }: Pick<QueueReceiver, 'url' | 'poolUrl' | 'name'>,
    handler: Handler<Message>,
    { engine = new Engine(), signal: stop, slots, grace, ...worker }: WorkOptions,
    group?: object,
): Promise<void> => {
    using managed = stop === undefined && !shuttingDown ? onShutdown() : undefined;
    const draining = stop ?? managed?.signal;
    if (draining === undefined || draining.aborted) return;
    const opening = JSON.stringify({ protocol, source: { url, pool_url: poolUrl, name, group }, slots, worker: { ...worker, grace_period: grace } }, encodeNumber);
    const { child, closed, messages, write } = await exchange(engine, 'work')
        .catch((cause: unknown) => { throw new Error(`The worker of ${name} could not start: ${explained(cause)}`, { cause }); });

    const running = new Map<string, ReturnType<typeof startAttempt>>();
    const receive = async (): Promise<'shutdown' | 'lost'> => {
        child.stdin.write(`${opening}\n`);
        using _stopping = addAbortListener(draining, () => { write('shutdown'); });
        const handle = await traced(handler);
        for await (const message of messages) {
            if (message === 'shutdown') return message;
            const { work: delivered, recorded, refused, cancel } = { ...message as WorkerMessage<Message> };
            if (delivered) {
                const attempt = startAttempt(name, delivered, handle, write, draining);
                running.set(delivered.delivery, attempt);
                void attempt.settled.then(() => running.delete(delivered.delivery));
            } else if (refused) running.get(refused.delivery)?.refuse(refused);
            else if (recorded) running.get(recorded.delivery)?.answer(recorded);
            else if (cancel) {
                running.get(cancel.delivery)?.cancel(cancel.reason);
                if (cancel.reason === 'suspended') running.delete(cancel.delivery);
            } else throw new TypeError(`The engine wrote ${inspect(message)}, which is no line of the worker protocol`);
        }
        return 'lost';
    };
    const ended = await receive().catch((cause: unknown) => {
        child.kill('SIGKILL');
        return new Error(`The worker of ${name} stopped: ${explained(cause)}`, { cause });
    });
    child.stdin.end();
    running.forEach(({ cancel }) => { cancel(ended === 'shutdown' ? ended : 'lost'); });
    await Promise.all(running.values().map(({ settled }) => settled));
    const status = await closed;
    if (Error.isError(ended)) throw ended;
    if (ended === 'shutdown' && child.exitCode === 0) return;
    const missing = ended === 'lost' ? ' before acknowledging shutdown' : '';
    throw new Error(`The worker of ${name} exited with ${status}${missing}`, { cause: { status: child.exitCode, signal: child.signalCode } });
};

/** Run the handler for each job of a queue, at least once, until a drain, which starts no further job and waits for the running ones. */
const work = <Message = Payload>(queue: QueueReceiver<Message>, handler: Handler<NoInfer<Message>>, options: WorkOptions = {}): Promise<void> => run(queue, handler, options);

/** Run the handler for each record of a stream, as `work` does for a queue. Workers of one name share the records, and each name gets all of them. */
const subscribe = <Message = Payload>(stream: Stream<Message>, name: string, handler: Handler<NoInfer<Message>>, { from, ...options }: SubscribeOptions = {}): Promise<void> =>
    run(stream, handler, options, { name: `${stream.app}/${name}`, from: typeof from === 'number' || typeof from === 'bigint' ? { at: from } : from });

// --- [EXPORTS] -------------------------------------------------------------------------

export {
    type BeginTransaction, CommitUnknownError, type EffectOutcome, EffectUnknownError, type Handler, type Job, type Outcome,
    type Payload, type QueueProducer, type QueueReceiver, type Recorded, type RetryPolicy, type Schedule, send, type SendOptions,
    type SendReceipt, signal, type Stream, subscribe, type SubscribeOptions, type Transaction, work, type WorkerOptions, type WorkOptions,
};
