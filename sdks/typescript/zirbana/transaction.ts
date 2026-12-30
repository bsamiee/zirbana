import { AsyncLocalStorage } from 'node:async_hooks';

// --- [TYPES] ---------------------------------------------------------------------------

type Awaitable<Value> = Value | PromiseLike<Value>;

interface Pending<Result> extends PromiseLike<Result> {
    signal?(signal: AbortSignal): unknown;
}

type Transaction =
    | { unsafe(text: string, parameters: (string | null)[]): Pending<readonly object[]> }
    | { query(text: string, parameters: (string | null)[]): Pending<{ readonly rows: readonly object[] }> };

/** Client that is in no transaction. That of Postgres.js does not fit, and a client of `pg` tells whether it is in one. */
type IdleClient = Transaction & {
    readonly savepoint?: never;
    getTransactionStatus?(): string | null;
};

type BeginTransaction<Connection extends Transaction> = (effect: (transaction: Connection) => Promise<void>) => Pending<unknown>;

/** Transaction that a factory gives its callback. The compiler infers from the last overload alone, and that of Postgres.js takes options before the callback. */
type TransactionOf<Begin> =
    Begin extends (options: string, effect: (transaction: infer Connection extends Transaction) => never) => unknown ? Connection
    : Begin extends (effect: (transaction: infer Connection extends Transaction) => never) => unknown ? Connection
    : never;

class CommitUnknownError extends Error {
    readonly job: string;
    readonly delivery: string;

    constructor(job: string, delivery: string, options?: ErrorOptions) {
        super(`The transaction of job ${job}, delivery ${delivery}, may have committed`, options);
        this.name = 'CommitUnknownError';
        this.job = job;
        this.delivery = delivery;
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

/** Write in a transaction of the app, and return the error that leaves the outcome of a complete one open. A transaction that wrote less throws, and writes nothing later. */
const commit = async (
    begin: BeginTransaction<Transaction>, signal: AbortSignal, write: (transaction: Transaction, active: AbortSignal) => Promise<void>,
): Promise<{ readonly error: unknown } | null> => {
    const scope = new AbortController();
    const active = AbortSignal.any([signal, scope.signal]);
    const progress: { stage: 'waiting' | 'writing' | 'written' } = { stage: 'waiting' };
    const update = async (transaction: Transaction): Promise<void> => {
        if (progress.stage !== 'waiting') throw new TypeError('Retry the job instead of repeating its transaction callback', { cause: scope.signal.reason });
        progress.stage = 'writing';
        active.throwIfAborted();
        await write(transaction, active);
        active.throwIfAborted();
        progress.stage = 'written';
    };
    const run = async (): Promise<void> => {
        const running = begin(AsyncLocalStorage.bind((transaction: Transaction) => update(transaction).catch((cause: unknown) => {
            scope.abort(cause);
            throw cause;
        })));
        running.signal?.(signal);
        await running;
        scope.signal.throwIfAborted();
    };
    const lost = await run().then(() => null, (error: unknown) => ({ error }));
    if (progress.stage === 'written') return lost;
    const { error } = lost ?? { error: new Error('Transaction ended before its callback completed') };
    scope.abort(error);
    throw error;
};

/** Refuse a client in a transaction, for a statement whose answer or whose lock would outlast it. */
const assertIdle = (client: IdleClient, advice: string): void => {
    if ('savepoint' in client || (client.getTransactionStatus?.() ?? 'I') !== 'I') throw new TypeError(advice);
};

const selected = async (transaction: Transaction, text: string, parameters: (string | null)[], signal?: AbortSignal): Promise<unknown> => {
    signal?.throwIfAborted();
    const pending = 'unsafe' in transaction ? transaction.unsafe(text, parameters) : transaction.query(text, parameters);
    if (signal) pending.signal?.(signal);
    const result = await pending;
    const [row = {}] = 'rows' in result ? result.rows : result;
    return Object.values(row)[0];
};

// --- [EXPORTS] -------------------------------------------------------------------------

export { assertIdle, type Awaitable, type BeginTransaction, commit, CommitUnknownError, type IdleClient, selected, type Transaction, type TransactionOf };
