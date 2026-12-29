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
): Promise<{ error: unknown } | null> => {
    const scope = new AbortController();
    let available: AbortSignal | undefined = AbortSignal.any([signal, scope.signal]);
    const state = { committing: false };
    try {
        const running = begin(async (transaction) => {
            const active = available;
            if (!active) throw new TypeError('Retry the job instead of repeating its transaction callback', { cause: scope.signal.reason });
            available = undefined;
            active.throwIfAborted();
            try {
                await write(transaction, active);
                active.throwIfAborted();
                state.committing = true;
            } catch (cause) {
                scope.abort(cause);
                throw cause;
            }
        });
        running.signal?.(signal);
        await running;
        if (!state.committing) throw new Error('Transaction ended before its callback completed', { cause: scope.signal.reason });
        return null;
    } catch (error) {
        if (state.committing) return { error };
        scope.abort(error);
        throw error;
    }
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
