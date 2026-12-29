import { AsyncLocalStorage } from 'node:async_hooks';
import { createHash } from 'node:crypto';
import { addAbortListener } from 'node:events';
import { format, inspect } from 'node:util';
import type { Payload, QueueReceiver, Receiver, Sender, Stream } from '#connections';
import type { Duration } from '#definition';
import { Engine } from '#engine';
import { encodeNumber, exchange } from '#exchange';
import { encodeMessage } from '#message';
import { protocol } from '#protocol';
import { type BeginTransaction, commit, CommitUnknownError, selected, type Transaction } from '#transaction';

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SENDS]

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
    completeInTransaction<Connection extends Transaction>(begin: BeginTransaction<Connection>, effect: (transaction: Connection) => Awaitable<unknown>): Promise<void>;
    /** Suspend the job and free its slot, once the steps called before are recorded. The call throws the reason of the signal, so that `finally` and `using` let go of what the handler holds. After the duration the handler runs again from its start and passes this call. The effect of a step can neither sleep nor wait. */
    sleep(duration: Duration): Promise<void>;
    /** Suspend the job as `sleep` does, until `signal` sends this name to its queue, before or after this call, or until the timeout. */
    wait(name: string, options: { readonly timeout: Duration }): Promise<{ readonly signal: unknown } | 'timeout'>;
}

/** `failed` keeps the job as a dead letter, and `retry` attempts it again after the delay or the backoff of the worker. A dead letter shows the reason. */
type Outcome =
    | { readonly failed: { readonly reason?: string | undefined }; readonly retry?: never }
    | { readonly retry: { readonly delay?: Duration | undefined; readonly reason?: string | undefined }; readonly failed?: never };

/** Handles one job. Returning nothing completes it and a throw retries it. The signal aborts with `timeout` when `grace` is left to finish, and with `shutdown`, `lost` or `suspended` once the attempt is over. */
type Handler<Message = Payload> = (job: Job<Message>, signal: AbortSignal) => Awaitable<Outcome | void>;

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

type Operation =
    | { readonly step: { readonly name: string } }
    | { readonly effect: { readonly name: string } }
    | { readonly sleep: { readonly duration: Duration } }
    | { readonly wait: { readonly name: string; readonly timeout: Duration } }
    | 'completion';

type Action =
    | { readonly open: { readonly within?: number | undefined; readonly operation: Operation } }
    | { readonly record: { readonly result?: unknown; readonly receipt?: string | undefined } }
    | 'prepare'
    | 'read';

interface Reservation {
    readonly key: string;
    readonly unknown: boolean;
    readonly receipt?: string;
}

type Answer = { readonly opened: Reservation } | { readonly recorded: unknown };

interface Events<Message> {
    readonly work: Delivery<Message>;
    readonly answer: RequestId & { readonly value: Answer };
    readonly refused: RequestId & { readonly reason: string };
    readonly cancel: { readonly delivery: string; readonly reason: string };
    readonly revoke: { readonly delivery: string; readonly reason: string };
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ENCODING]

const encodeResult = (value: unknown): unknown =>
    (JSON.parse(JSON.stringify([value], encodeNumber), (_key, held: unknown, { source = '' }) => (typeof held === 'number' ? JSON.rawJSON(source) : held)) as [unknown])[0];

const idempotencyKey = (id: string, name: string): string =>
    createHash('md5').update(`${id}/key:${name}`).digest('hex').replace(/^(.{8})(.{4})(.{4})(.{4})/u, '$1-$2-$3-$4-');

const causes = (error: unknown): ReadonlySet<unknown> => {
    const chain = new Set([error]);
    for (const cause of chain) {
        const inner = Error.isError(cause) ? [...(cause instanceof AggregateError ? cause.errors as unknown[] : []), cause.cause] : [];
        for (const next of inner.filter((given) => given !== undefined)) chain.add(next);
    }
    return chain;
};

const explained = (error: unknown): string => Array.from(causes(error), (cause) => (Error.isError(cause) ? cause.message || cause.name : format(cause))).join(': ');

/** A failed call as the engine reads it. The SQLSTATE of a refused statement tells it a changed workflow from a lost connection. */
const failure = (error: unknown): { readonly reason: string; readonly code?: string | undefined } => {
    const codes = causes(error).values().map((cause) => (Error.isError(cause) && 'code' in cause ? String(cause.code) : ''));
    return { reason: explained(error).toWellFormed(), code: codes.find((code) => /^[\dF-X][\dA-Z]{4}$/u.test(code)) };
};

/** Whether PostgreSQL refused a commit, so that nothing was written. A lost connection, a shutdown or a crash leaves the outcome open. */
const isRefused = (error: unknown): boolean => {
    const { code } = failure(error);
    return code !== undefined && !['08', '57', '58', 'XX'].includes(code.slice(0, 2));
};

// --- [TELEMETRY]

const load = () => Promise.try(() => import.meta.resolve('@opentelemetry/api')).then(
    () => import('@opentelemetry/api').catch((error: unknown) => {
        process.emitWarning(`@opentelemetry/api is installed and does not load, so jobs carry no trace: ${explained(error)}`);
        return null;
    }),
    () => null,
);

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

/** Send a job to a queue or a record to a stream in the transaction that records the change, so both commit or neither does. A payload that the declared schema does not admit throws a `TypeError` before the transaction sees it. */
const send = async <Message extends Payload = Payload>(
    transaction: Transaction,
    queue: Sender<Message>,
    payload: NoInfer<Message>,
    { key, keyRetention, delay, headers }: SendOptions = {},
): Promise<SendReceipt> => {
    const message = encodeMessage(queue, payload);
    const trace = {};
    const found = await telemetry();
    found?.propagation.inject(found.context.active(), trace);
    const id = await selected(transaction, 'SELECT jobs.send($1, $2::text::json, $3, $4::interval, $5::text::jsonb, $6::interval)::text', [
        queue.name, message, key ?? null, delay ?? null, JSON.stringify({ ...trace, ...headers }), keyRetention ?? null,
    ]);
    return { id: String(id) };
};

/** Resume the jobs of a queue that wait for this name, now or later, and return how many woke. The first signal of a name stands, and a queue in another database counts none. */
const signal = async (transaction: Transaction, queue: Pick<QueueReceiver, 'name'> & { readonly role: 'private' | 'sender' | 'receiver' }, name: string, payload: Payload = null): Promise<number> =>
    Number(await selected(transaction, 'SELECT jobs.signal($1, $2, $3::text::json)', [queue.name, name, JSON.stringify(payload, encodeNumber)]));

// --- [ATTEMPTS]

const parentStep = new AsyncLocalStorage<RequestId>();

const settlement = (answer: Outcome | void) => {
    const { failed, retry }: { readonly failed?: Outcome['failed']; readonly retry?: Outcome['retry'] } = { ...answer };
    return failed ? { failed: { reason: failed.reason?.toWellFormed() } }
        : retry ? { retry: { delay: retry.delay, reason: retry.reason?.toWellFormed() } }
        : undefined;
};

const recorded = (answer: Answer): unknown => {
    if ('recorded' in answer) return answer.recorded;
    throw new TypeError('The engine answered without a recorded result');
};

const startAttempt = <Message>(queue: string, delivered: Delivery<Message>, handler: Handler<Message>, write: (message: unknown) => void) => {
    const { headers, payload, ...entry } = { ...delivered, enqueued: new Date(delivered.enqueued) };
    const { id, delivery, attempt } = entry;
    const controller = new AbortController();
    const lease = new AbortController();
    const pending = new Map<number, PromiseWithResolvers<Answer>>();
    const calls = new Set<Promise<unknown>>();
    let isOver = false;
    let requests = 0;

    // --- [CALLS]

    const tell = (message: unknown): void => { if (!lease.signal.aborted) write(message); };

    const ask = async (request: number, action: Action): Promise<Answer> => {
        lease.signal.throwIfAborted();
        const reply = Promise.withResolvers<Answer>();
        pending.set(request, reply);
        try {
            write({ call: { delivery, request, action } });
            const answer = await reply.promise;
            lease.signal.throwIfAborted();
            return answer;
        } finally {
            pending.delete(request);
        }
    };

    const open = (request: number, operation: Operation): Promise<Answer> => {
        const parent = parentStep.getStore();
        return ask(request, { open: { within: parent?.delivery === delivery ? parent.request : undefined, operation } });
    };

    const call = <Result>(run: (request: number) => Promise<Result>): Promise<Result> => {
        if (isOver) return Promise.reject(new Error(`Job ${id} already ended`));
        const request = ++requests;
        const result = run(request).then((value) => {
            tell({ end: { delivery, request } });
            return value;
        }, (error: unknown) => {
            tell({ end: { delivery, request, failure: failure(error) } });
            throw error;
        });
        const leave = (): boolean => calls.delete(ended);
        const ended = result.then(leave, leave);
        calls.add(ended);
        return result;
    };

    const idle = async (): Promise<void> => {
        if (calls.size === 0) return;
        await Promise.all(calls);
        await idle();
    };

    const perform = <Result>(operation: Operation, effect: (request: number, reservation: Reservation) => Promise<Answer>): Promise<Result> =>
        call(async (request) => {
            const answer = await open(request, operation);
            return recorded('opened' in answer ? await parentStep.run({ delivery, request }, effect, request, answer.opened) : answer) as Result;
        });

    const suspend = <Result>(operation: Operation): Promise<Result> => call(async (request) => recorded(await open(request, operation)) as Result);

    // --- [TRANSACTIONS]

    const transact = <Connection extends Transaction>(
        begin: BeginTransaction<Connection>,
        update: (transaction: Connection, execute: (text: string, ...values: string[]) => Promise<unknown>) => Promise<void>,
    ) => commit(begin, lease.signal, async (transaction, active) => {
        const execute = (text: string, ...values: string[]) => selected(transaction, text, [id, delivery, ...values], active);
        await execute('SELECT jobs.open_operation($1::uuid, $2::uuid)');
        active.throwIfAborted();
        await update(transaction, execute);
    });

    const confirm = async (request: number, lost: { readonly error: unknown } | null): Promise<Answer> => {
        if (lost !== null && isRefused(lost.error)) throw lost.error;
        const answer = await ask(request, 'read').catch((cause: unknown) => {
            throw lost === null ? cause : new CommitUnknownError(id, delivery, { cause: new AggregateError([lost.error, cause]) });
        });
        if ('recorded' in answer) return answer;
        throw lost === null ? new CommitUnknownError(id, delivery) : lost.error;
    };

    // --- [JOB]

    const methods: Omit<Job<Message>, keyof Delivery<Message>> & {
        toJSON(): object;
        [inspect.custom](): typeof entry;
    } = {
        idempotencyKey: (name) => idempotencyKey(id, name),
        step: (name, effect) => perform({ step: { name } }, async (request) => ask(request, { record: { result: encodeResult(await effect()) } })),
        stepExternal: (name, lookup, effect) => perform({ effect: { name } }, async (request, { key, unknown, receipt: saved }) => {
            const uncertain = (receipt: string | undefined, cause?: unknown): never => { throw new EffectUnknownError(key, receipt, { cause }); };
            const dispatch = async () => {
                await ask(request, 'prepare');
                return Promise.try(effect, key).catch((cause: unknown) => uncertain(saved, cause));
            };
            const earlier = unknown ? await Promise.try(lookup, key, saved).catch((cause: unknown) => uncertain(saved, cause)) : 'absent';
            const outcome = earlier === 'absent' ? await dispatch() : earlier;
            const { result, fault }: { readonly result?: unknown; readonly fault?: unknown } = 'result' in outcome
                ? await Promise.try(encodeResult, outcome.result).then((value) => ({ result: value }), (cause: unknown) => ({ fault: cause }))
                : {};
            const answer = await ask(request, { record: { result, receipt: outcome.receipt } }).catch((cause: unknown) => uncertain(outcome.receipt ?? saved, fault ?? cause));
            return 'recorded' in answer ? answer : uncertain(answer.opened.receipt, fault);
        }),
        stepInTransaction: (name, begin, effect) => perform({ step: { name } }, async (request, { key }) =>
            confirm(request, await transact(begin, async (transaction, execute) => {
                const result = await effect(transaction);
                await ask(request, 'prepare');
                await execute('SELECT jobs.finish_step($1::uuid, $2::uuid, $3::uuid, $4::text::jsonb) IS NOT NULL', key, JSON.stringify(result ?? null, encodeNumber));
            }))),
        completeInTransaction: (begin, effect) => call(async (request) => {
            await open(request, 'completion');
            const lost = await transact(begin, async (transaction, execute) => {
                await effect(transaction);
                const applied = await execute('SELECT jobs.complete($1::uuid, $2::uuid)');
                if (applied !== true) throw new Error(`An earlier transaction already completed job ${id}`);
            });
            if (lost !== null) await confirm(request, lost);
        }),
        sleep: async (duration) => { await suspend({ sleep: { duration } }); },
        wait: (name, { timeout }) => suspend({ wait: { name, timeout } }),
        toJSON: () => typeof entry.position === 'bigint' ? { ...entry, position: encodeNumber('position', entry.position) } : entry,
        [inspect.custom]: () => entry,
    };
    const job: Job<Message> = Object.assign(Object.create(methods) as typeof methods, entry, { headers, payload });

    const settle = async (): Promise<void> => {
        const outcome = await Promise.try(handler, job, controller.signal).then((answer) => settlement(answer) ?? 'completed', (error: unknown) => {
            if (controller.signal.aborted && causes(error).has(controller.signal.reason)) return settlement({ retry: {} });
            console.error(`Job ${id} attempt ${attempt} of ${queue} failed:`, error);
            return settlement({ retry: { reason: explained(error) } });
        });
        await idle();
        isOver = true;
        tell({ complete: { delivery, outcome } });
    };
    return {
        settled: settle(),
        answer: ({ request, value }: Events<Message>['answer']): void => { pending.get(request)?.resolve(value); },
        refuse: ({ request, reason }: Events<Message>['refused']): void => { pending.get(request)?.reject(new Error(reason)); },
        cancel: (reason: string): void => { controller.abort(reason); },
        revoke: (reason: string): void => {
            controller.abort(reason);
            lease.abort(controller.signal.reason);
            pending.forEach(({ reject }) => { reject(lease.signal.reason); });
        },
    };
};

// --- [WORKERS]

let termination = new AbortController();
let terminable = 0;

const terminate = (): void => {
    process.off('SIGTERM', terminate).off('SIGINT', terminate);
    termination.abort();
};

const untilTerminated = () => {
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

const run = async <Message>(
    { url, poolUrl, name, message: schema }: Pick<QueueReceiver, 'url' | 'poolUrl' | 'name' | 'message'>,
    handler: Handler<Message>,
    { engine = new Engine(), signal: stop, slots, grace, ...worker }: WorkOptions,
    group?: object,
): Promise<void> => {
    using scope = stop === undefined ? untilTerminated() : { signal: stop, [Symbol.dispose]: () => {} };
    const { signal: draining } = scope;
    if (draining.aborted) return;
    const opening = JSON.stringify({ protocol, source: { url, pool_url: poolUrl, name, group }, slots, worker: { ...worker, message: schema, grace_period: grace } }, encodeNumber);
    const { child, closed, messages, write } = await exchange(engine, 'work')
        .catch((cause: unknown) => { throw new Error(`The worker of ${name} could not start: ${explained(cause)}`, { cause }); });

    const running = new Map<string, ReturnType<typeof startAttempt>>();
    const receive = async (): Promise<'shutdown' | 'lost'> => {
        child.stdin.write(`${opening}\n`);
        using _stopping = addAbortListener(draining, () => { write('shutdown'); });
        const handle = await traced(handler);
        const events: { readonly [Kind in keyof Events<Message>]: (event: Events<Message>[Kind]) => void } = {
            work: (delivered) => {
                const attempt = startAttempt(name, delivered, handle, write);
                running.set(delivered.delivery, attempt);
                void attempt.settled.then(() => running.delete(delivered.delivery));
            },
            answer: (reply) => { running.get(reply.delivery)?.answer(reply); },
            refused: (refusal) => { running.get(refusal.delivery)?.refuse(refusal); },
            cancel: ({ delivery, reason }) => { running.get(delivery)?.cancel(reason); },
            revoke: ({ delivery, reason }) => { running.get(delivery)?.revoke(reason); },
        };
        const isKind = (kind: string): kind is keyof Events<Message> => Object.hasOwn(events, kind);
        for await (const line of messages) {
            if (line === 'shutdown') return line;
            const [[kind, event] = ['']] = Object.entries({ ...line as Partial<Events<Message>> });
            if (!isKind(kind)) throw new TypeError(`The engine wrote ${inspect(line)}, which is no line of the worker protocol`);
            events[kind](event as never);
        }
        return 'lost';
    };
    const ended = await receive().catch((cause: unknown) => {
        child.kill('SIGKILL');
        return new Error(`The worker of ${name} stopped: ${explained(cause)}`, { cause });
    });
    child.stdin.end();
    running.forEach(({ revoke }) => { revoke(ended === 'shutdown' ? ended : 'lost'); });
    await Promise.all(running.values().map(({ settled }) => settled));
    const status = await closed;
    if (Error.isError(ended)) throw ended;
    if (ended === 'shutdown' && child.exitCode === 0) return;
    const missing = ended === 'lost' ? ' before acknowledging shutdown' : '';
    throw new Error(`The worker of ${name} exited with ${status}${missing}`, { cause: { status: child.exitCode, signal: child.signalCode } });
};

/** Run the handler for each job of a queue, at least once, until a drain, which starts no further job and waits for the running ones. */
const work = <Message = Payload>(queue: Receiver<Message>, handler: Handler<NoInfer<Message>>, options: WorkOptions = {}): Promise<void> => run(queue, handler, options);

/** Run the handler for each record of a stream, as `work` does for a queue. Workers of one name share the records, and each name gets all of them. */
const subscribe = <Message = Payload>(stream: Stream<Message>, name: string, handler: Handler<NoInfer<Message>>, { from, ...options }: SubscribeOptions = {}): Promise<void> =>
    run(stream, handler, options, { name: `${stream.app}/${name}`, from: typeof from === 'number' || typeof from === 'bigint' ? { at: from } : from });

// --- [EXPORTS] -------------------------------------------------------------------------

export {
    type BeginTransaction, CommitUnknownError, type EffectOutcome, EffectUnknownError, type Handler, type Job, type Outcome, type Recorded, type RetryPolicy, type Schedule, send, type SendOptions,
    type SendReceipt, signal, subscribe, type SubscribeOptions, type Transaction, work, type WorkerOptions, type WorkOptions,
};
