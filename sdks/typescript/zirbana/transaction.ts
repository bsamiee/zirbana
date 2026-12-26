// --- [TYPES] ---------------------------------------------------------------------------

interface Pending<Result> extends PromiseLike<Result> {
    signal?(signal: AbortSignal): unknown;
}

export type Transaction =
    | { unsafe(text: string, parameters: (string | null)[]): Pending<readonly object[]> }
    | { query(text: string, parameters: (string | null)[]): Pending<{ readonly rows: readonly object[] }> };

export type BeginTransaction<Connection extends Transaction> = (effect: (transaction: Connection) => Promise<void>) => Pending<unknown>;

export class CommitUnknownError extends Error {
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

export const selected = async (transaction: Transaction, text: string, parameters: (string | null)[], signal?: AbortSignal): Promise<unknown> => {
    signal?.throwIfAborted();
    const pending = 'unsafe' in transaction ? transaction.unsafe(text, parameters) : transaction.query(text, parameters);
    if (signal) pending.signal?.(signal);
    const result = await pending;
    const [row = {}] = 'rows' in result ? result.rows : result;
    return Object.values(row)[0];
};
