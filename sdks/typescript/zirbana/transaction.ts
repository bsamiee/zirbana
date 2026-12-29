// --- [TYPES] ---------------------------------------------------------------------------

interface Pending<Result> extends PromiseLike<Result> {
    signal?(signal: AbortSignal): unknown;
}

type Transaction =
    | { unsafe(text: string, parameters: (string | null)[]): Pending<readonly object[]> }
    | { query(text: string, parameters: (string | null)[]): Pending<{ readonly rows: readonly object[] }> };

type BeginTransaction<Connection extends Transaction> = (effect: (transaction: Connection) => Promise<void>) => Pending<unknown>;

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

const commit = async <Connection extends Transaction>(
    begin: BeginTransaction<Connection>, signal: AbortSignal, write: (transaction: Connection, active: AbortSignal) => Promise<void>,
): Promise<{ readonly error: unknown } | null> => {
    const scope = new AbortController();
    const active = AbortSignal.any([signal, scope.signal]);
    const written = Promise.withResolvers<true>();
    let callbacks = 0;
    const update = async (transaction: Connection): Promise<void> => {
        callbacks += 1;
        if (callbacks > 1) throw new TypeError('Retry the job instead of repeating its transaction callback', { cause: scope.signal.reason });
        active.throwIfAborted();
        await write(transaction, active);
        active.throwIfAborted();
        written.resolve(true);
    };
    const run = async (): Promise<void> => {
        const running = begin((transaction) => update(transaction).catch((cause: unknown) => {
            scope.abort(cause);
            throw cause;
        }));
        running.signal?.(signal);
        await running;
        scope.signal.throwIfAborted();
    };
    const lost = await run().then(() => null, (error: unknown) => ({ error }));
    if (await Promise.race([written.promise, Promise.resolve(false)])) return lost;
    scope.abort(lost?.error);
    throw lost === null ? new Error('Transaction ended before its callback completed') : lost.error;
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

export { type BeginTransaction, commit, CommitUnknownError, selected, type Transaction };
