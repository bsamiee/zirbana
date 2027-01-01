import { AsyncLocalStorage } from 'node:async_hooks';
import { hash } from 'node:crypto';
import { addAbortListener } from 'node:events';
import { setImmediate } from 'node:timers/promises';
import { inspect } from 'node:util';
import type { Payload } from '#connections';
import type { Duration } from '#definition';
import { encode, encodeNumber, type Written } from '#exchange';
import { describeFailure, explain } from '#failure';
import type { Action, Answer, CancellationReason, Envelope, Operation, Request, Reservation, Response } from '#protocol';
import { type Awaitable, type BeginTransaction, commit, CommitUnknownError, selected, type Transaction, type TransactionOf } from '#transaction';

// --- [TYPES] ---------------------------------------------------------------------------

// --- [RESULTS]

/** What JSON makes of a value: a `Date` its text, nothing `null`, a small `bigint` a `number`, a `Map` or `Set` an empty record, and a record without its functions. */
type Recorded<Value> =
    unknown extends Value ? Value
    : Value extends undefined | void ? null
    : Value extends bigint ? bigint | number
    : Value extends { toJSON(...given: never): infer Encoded } ? Recorded<Encoded>
    : Value extends ReadonlyMap<unknown, unknown> | ReadonlySet<unknown> ? Readonly<Record<string, never>>
    : Value extends readonly unknown[] ? { [Index in keyof Value]: Recorded<Value[Index]> }
    : Value extends object ? {
        [Key in keyof Value as Value[Key] extends (...given: never) => unknown ? never : Key]: Recorded<Exclude<Value[Key], undefined>> | Extract<Value[Key], undefined>
    }
    : Value;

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

// --- [PAUSES]

/** What a handler passes to its worker with `yield*`. */
type SuspendingOperation = Extract<Operation, { readonly sleep: unknown } | { readonly wait: unknown }>;

/** A `sleep` or a `wait`, which takes effect once the handler passes it on with `yield*`. */
interface Suspension<out Result> {
    readonly [Symbol.iterator]: () => Generator<SuspendingOperation, Result, unknown>;
    /** Never present. It lets the compiler refuse `await`, which cannot end a handler. */
    readonly then?: (use: never) => never;
}

// --- [JOBS]

/** One attempt at a job of a queue or a record of a stream. Its log form leaves out the headers and the payload. */
interface Job<Message = Payload> {
    /** Stays the same on every attempt, so it can make an outside effect safe to repeat. */
    readonly id: string;
    /** Names this attempt alone. */
    readonly delivery: string;
    /** Counts from 1. */
    readonly attempt: number;
    readonly enqueued: Date;
    /** When the job ends as a dead letter if it has not completed, whatever attempts, delays and pauses it has left. */
    readonly deadline?: Date;
    /** Place of a record in its stream. */
    readonly position?: number | bigint;
    /** What the sender stated, and `schedule` with the name of the schedule that sent the job. */
    readonly headers: Readonly<Record<string, string>>;
    readonly payload: Message;
    /** The same key for a name in every step and attempt of this job. */
    idempotencyKey(name: string): string;
    /** Run the effect and record its result, which every later attempt gets back without running it. An attempt lost before the record runs the effect again. A job cannot pass a step whose effect threw, so return a failure you expect. Steps run side by side under `Promise.all`, and an effect can take steps of its own. */
    step<Result>(name: string, effect: () => Awaitable<Result>): Promise<Recorded<Result>>;
    stepExternal<Result>(
        name: string,
        lookup: (key: string, receipt?: string) => Awaitable<EffectOutcome<Result> | 'absent'>,
        effect: (key: string) => Awaitable<EffectOutcome<Result>>,
    ): Promise<Recorded<Result>>;
    stepInTransaction<Begin extends BeginTransaction<Transaction>, Result>(name: string, begin: Begin, effect: (transaction: TransactionOf<Begin>) => Awaitable<Result>): Promise<Recorded<Result>>;
    completeInTransaction<Begin extends BeginTransaction<Transaction>>(begin: Begin, effect: (transaction: TransactionOf<Begin>) => Awaitable<unknown>): Promise<void>;
    /** Suspend the job and free its slot, once the steps called before are recorded: `yield* job.sleep('1h')` in an `async function*`. The handler ends there, with its `finally` and `using`. After the duration it runs again from its start and passes this call. */
    sleep(duration: Duration): Suspension<void>;
    /** Suspend the job as `sleep` does, until `signal` sends this name to its queue, before or after this call, or until the timeout. */
    wait(name: string, options: { readonly timeout: Duration }): Suspension<{ readonly signal: unknown } | 'timeout'>;
}

/** `failed` keeps the job as a dead letter, and `retry` attempts it again after the delay or the backoff of the worker. A dead letter shows the reason. */
type Outcome =
    | { readonly failed: { readonly reason?: string | undefined }; readonly retry?: never }
    | { readonly retry: { readonly delay?: Duration | undefined; readonly reason?: string | undefined }; readonly failed?: never };

/** Aborts with `timeout` or `expired`, the deadline of the job, while the grace period is left to finish. Once the attempt is over it aborts with `shutdown`, `lost` or `suspended`. */
interface Cancellation extends AbortSignal {
    readonly reason: CancellationReason | undefined;
}

/** What a handler that sleeps or waits returns. */
type Workflow = AsyncGenerator<SuspendingOperation, Outcome | void, unknown> | Generator<SuspendingOperation, Outcome | void, unknown>;

/** Handles one job. Returning nothing completes it and a throw retries it. A handler that sleeps or waits is an `async function*`. */
type Handler<Message = Payload> = (job: Job<Message>, signal: Cancellation) => Awaitable<Outcome | void> | Workflow;

/** What the engine tells about a delivery, by the key of its message. */
type Events = { readonly [Case in Exclude<Response, string> as keyof Case]: Case[keyof Case] };

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ENCODING]

const idempotencyKey = (id: string, name: string): string => hash('md5', `${id}/key:${name}`).replace(/^(.{8})(.{4})(.{4})(.{4})/u, '$1-$2-$3-$4-');

const settlement = (answer: Outcome | void) => {
    const { failed, retry }: { readonly failed?: Outcome['failed']; readonly retry?: Outcome['retry'] } = { ...answer };
    return failed ? { failed: { reason: failed.reason?.toWellFormed() } }
        : retry ? { retry: { delay: retry.delay, reason: retry.reason?.toWellFormed() } }
        : 'completed';
};

/** Why JSON cannot hold a value, if it cannot. */
const findFault = (value: unknown): unknown => {
    try {
        encode(value);
        return undefined;
    } catch (fault) {
        return fault;
    }
};

/** Whether an attempt that was cancelled failed by that alone, as `fetch` and the functions of Node reject at the signal. */
const isCancellation = (error: unknown, { aborted, reason }: Cancellation): boolean =>
    aborted && (error === reason || (Error.isError(error) && 'code' in error && error.code === 'ABORT_ERR'));

const recorded = (answer: Answer): unknown => {
    if ('recorded' in answer) return answer.recorded;
    throw new TypeError('The engine answered without a recorded result');
};

// --- [ATTEMPTS]

/** The operation of a job whose callback runs here, around which the next one is nested. */
const enclosing = new AsyncLocalStorage<{ readonly delivery: string; readonly request: number }>();

/** Run the handler for one delivery, answer its calls and settle it once the last of them has ended. */
const startAttempt = <Message>(source: string, { headers, payload, deadline, position, ...lease }: Envelope, handler: Handler<Message>, write: (request: Written<Request>) => void) => {
    const { id, delivery, attempt } = lease;
    const cancellation = new AbortController();
    const revocation = new AbortController();
    const waiting = new Map<number, PromiseWithResolvers<Answer>>();
    const pauses = new Set<SuspendingOperation>();
    const calls = new Set<Promise<unknown>>();
    let last = 0;
    let isOver = false;
    /** Holds failures back from a handler at a pause, and for good from one that has ended. Nobody listens to its `Promise.all` then, and a rejection of that ends the program. */
    let gate: PromiseWithResolvers<void> | undefined;

    // --- [CALLS]

    const tell = (message: Written<Request>): void => { if (!revocation.signal.aborted) write(message); };

    addAbortListener(revocation.signal, () => { for (const { reject } of waiting.values()) reject(revocation.signal.reason); });

    const ask = async (request: number, action: Written<Action>): Promise<Answer> => {
        revocation.signal.throwIfAborted();
        const reply = Promise.withResolvers<Answer>();
        waiting.set(request, reply);
        try {
            write({ call: { delivery, request, action } });
            return await reply.promise;
        } finally {
            waiting.delete(request);
        }
    };

    const findEnclosing = (): number | undefined => {
        const around = enclosing.getStore();
        return around?.delivery === delivery ? around.request : undefined;
    };

    const open = (request: number, operation: Operation): Promise<Answer> => ask(request, { open: { within: findEnclosing(), operation } });

    const findRefusal = (): Error | undefined =>
        isOver ? new Error(`Job ${id} already ended`)
        : pauses.size > 0 ? new TypeError(`Job ${id} did not pause, as its handler dropped a pause. Write \`yield* job.sleep(…)\` or \`yield* job.wait(…)\` in an \`async function*\``)
        : undefined;

    /** Tell the engine how a call ended, and keep the job open until then. */
    const track = <Result>(run: (request: number) => Promise<Result>): Promise<Result> => {
        const request = ++last;
        const result = run(request).then((value) => {
            tell({ end: { delivery, request } });
            return value;
        }, (error: unknown) => {
            tell({ end: { delivery, request, failure: describeFailure(error) } });
            throw error;
        });
        const leave = (): boolean => calls.delete(ended);
        const ended = result.then(leave, leave);
        calls.add(ended);
        return result;
    };

    /** Track a call of the handler, or of an effect, which runs on while the handler is at a pause. */
    const call = <Result>(run: (request: number) => Promise<Result>): Promise<Result> => {
        const refusal = findRefusal();
        if (refusal) return Promise.reject(refusal);
        const result = track(run);
        if (findEnclosing() !== undefined) return result;
        const delivered = result.catch(async (error: unknown): Promise<never> => {
            await gate?.promise;
            throw error;
        });
        delivered.catch(() => {});
        return delivered;
    };

    const idle = async (): Promise<void> => {
        if (calls.size === 0) return;
        await Promise.all(calls);
        await idle();
    };

    const perform = <Result>(operation: Operation, effect: (request: number, reservation: Reservation) => Promise<Answer>): Promise<Result> =>
        call(async (request) => {
            const answer = await open(request, operation);
            return recorded('opened' in answer ? await enclosing.run({ delivery, request }, effect, request, answer.opened) : answer) as Result;
        });

    // --- [TRANSACTIONS]

    const transact = (
        begin: BeginTransaction<Transaction>,
        update: (transaction: Transaction, execute: (text: string, ...values: string[]) => Promise<unknown>) => Promise<void>,
    ) => commit(begin, revocation.signal, async (transaction, active) => {
        const execute = (text: string, ...values: string[]) => selected(transaction, text, [id, delivery, ...values], active);
        await execute('SELECT jobs.open_operation($1::uuid, $2::uuid)');
        active.throwIfAborted();
        await update(transaction, execute);
    });

    const confirm = async (request: number, lost: { readonly error: unknown } | null): Promise<Answer> => {
        const answer = await ask(request, 'read').catch((cause: unknown) => {
            throw lost === null ? cause : new CommitUnknownError(id, delivery, { cause: new AggregateError([lost.error, cause]) });
        });
        if ('recorded' in answer) return answer;
        throw lost === null ? new CommitUnknownError(id, delivery) : lost.error;
    };

    // --- [PAUSES]

    const suspend = <Result>(pause: SuspendingOperation): Suspension<Result> => {
        pauses.add(pause);
        return { *[Symbol.iterator]() { return (yield pause) as Result; } };
    };

    /** Drive a handler that pauses. The engine answers a pause that is over, and a revocation ends the handler at one that is not. */
    const follow = (workflow: Workflow): Promise<Outcome | void> => {
        const advance = async (turn: ReturnType<Workflow['next']>): Promise<Outcome | void> => {
            const { done, value } = await turn;
            if (done) return value;
            pauses.delete(value);
            gate ??= Promise.withResolvers<void>();
            const refusal = findRefusal();
            const passed = refusal ? Promise.reject<unknown>(refusal) : track(async (request) => recorded(await open(request, value)));
            const resume = await passed.then(
                (result) => () => workflow.next(result),
                (error: unknown) => () => (revocation.signal.aborted ? workflow.return(undefined) : workflow.throw(error)),
            );
            const next = Promise.try(resume);
            const isAtRest = await Promise.race([next.then(() => true, () => true), setImmediate(false)]);
            if (!isAtRest) {
                gate.resolve();
                gate = undefined;
            }
            return advance(next);
        };
        return advance(workflow.next());
    };

    // --- [JOB]

    const entry = {
        ...lease,
        enqueued: new Date(lease.enqueued),
        ...typeof deadline === 'string' && { deadline: new Date(deadline) },
        ...position !== undefined && position !== null && { position },
    };
    const methods: Omit<Job<Message>, keyof Envelope> & { toJSON(): object; [inspect.custom](): object } = {
        idempotencyKey: (name) => idempotencyKey(id, name),
        step: (name, effect) => perform({ step: { name } }, async (request) => ask(request, { record: { result: (await effect()) ?? null } })),
        stepExternal: (name, lookup, effect) => perform({ effect: { name } }, async (request, { key, unknown, receipt }) => {
            const saved = receipt ?? undefined;
            const certain = async <Value>(given: () => Awaitable<Value>, known = saved, fault?: unknown): Promise<Value> => {
                try {
                    return await given();
                } catch (cause) {
                    throw new EffectUnknownError(key, known, { cause: fault ?? cause });
                }
            };
            const found = unknown ? await certain(() => lookup(key, saved)) : 'absent';
            if (found === 'absent') await ask(request, 'prepare');
            const outcome = found === 'absent' ? await certain(() => effect(key)) : found;
            const fault = findFault(outcome.result);
            const result = 'result' in outcome && fault === undefined ? outcome.result ?? null : undefined;
            const answer = await certain(() => ask(request, { record: { result, receipt: outcome.receipt } }), outcome.receipt ?? saved, fault);
            if ('recorded' in answer) return answer;
            throw new EffectUnknownError(key, answer.opened.receipt ?? undefined, { cause: fault });
        }),
        stepInTransaction: (name, begin, effect) => perform({ step: { name } }, async (request, { key }) =>
            confirm(request, await transact(begin, async (transaction, execute) => {
                const result = encode((await effect(transaction as never)) ?? null);
                await ask(request, 'prepare');
                await execute('SELECT jobs.finish_step($1::uuid, $2::uuid, $3::uuid, $4::text::jsonb) IS NOT NULL', key, result);
            }))),
        completeInTransaction: (begin, effect) => call(async (request) => {
            await open(request, 'completion');
            const lost = await transact(begin, async (transaction, execute) => {
                await effect(transaction as never);
                const applied = await execute('SELECT jobs.complete($1::uuid, $2::uuid)');
                if (applied !== true) throw new Error(`An earlier transaction already completed job ${id}`);
            });
            if (lost !== null) await confirm(request, lost);
        }),
        sleep: (duration) => suspend({ sleep: { duration } }),
        wait: (name, { timeout }) => suspend({ wait: { name, timeout } }),
        toJSON: () => ({ ...entry, position: encodeNumber('position', entry.position) }),
        [inspect.custom]: () => entry,
    };
    const job: Job<Message> = Object.assign(Object.create(methods) as typeof methods, entry, { headers, payload: payload as Message });

    // --- [SETTLEMENT]

    const handle = async () => {
        const handling = handler(job, cancellation.signal);
        const outcome = await (handling instanceof Object && 'next' in handling ? follow(handling) : handling);
        const refusal = findRefusal();
        if (refusal) throw refusal;
        return settlement(outcome);
    };

    const settle = async (): Promise<void> => {
        const outcome = await handle().catch((error: unknown) => {
            if (isCancellation(error, cancellation.signal)) return settlement({ retry: {} });
            console.error(`Job ${id} attempt ${attempt} of ${source} failed:`, error);
            return settlement({ retry: { reason: explain(error) } });
        });
        gate ??= Promise.withResolvers<void>();
        await idle();
        isOver = true;
        tell({ complete: { delivery, outcome } });
    };
    return {
        settled: settle(),
        answer: ({ request, value }: Events['answer']): void => { waiting.get(request)?.resolve(value); },
        refuse: ({ request, reason }: Events['refused']): void => { waiting.get(request)?.reject(new Error(reason)); },
        cancel: (reason: CancellationReason): void => { cancellation.abort(reason); },
        revoke: (reason: CancellationReason): void => {
            revocation.abort(cancellation.signal.reason ?? reason);
            cancellation.abort(reason);
        },
    };
};

// --- [EXPORTS] -------------------------------------------------------------------------

export { type Cancellation, type EffectOutcome, EffectUnknownError, type Events, type Handler, type Job, type Outcome, type Recorded, startAttempt, type SuspendingOperation, type Suspension, type Workflow };
