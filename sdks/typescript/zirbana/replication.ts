import type { RelationalDatabase } from '#connections';
import { assertIdle, type Awaitable, type BeginTransaction, type IdleClient, selected, type Transaction, type TransactionOf } from '#transaction';

// --- [VALUES] --------------------------------------------------------------------------

/** Longest wait that PostgreSQL takes, in milliseconds. */
const LONGEST_WAIT = 2 ** 31 - 1;

// --- [TYPES] ---------------------------------------------------------------------------

type Database = Pick<RelationalDatabase, 'poolUrl' | 'readUrl'>;

interface ReadOptions {
    /** Milliseconds a standby has to catch up before the read goes to the writer. */
    readonly timeout: number;
}

// --- [OPERATIONS] ----------------------------------------------------------------------

/**
 * Position of the writer behind everything this program committed, as text for a cookie, a header or the payload of a job. It is empty for a database without a standby.
 *
 * @param writer Client on `poolUrl` after the commit. One that is still in a transaction is refused, as the commit would come behind the position.
 */
const currentPosition = async (writer: IdleClient, { poolUrl, readUrl }: Database): Promise<string> => {
    assertIdle(writer, 'Commit the transaction before you ask for its position');
    return readUrl === poolUrl ? '' : String(await selected(writer, 'SELECT wal_positions.current()', []));
};

/** Whether the standby of this transaction has replayed a position. The wait comes before every statement that fixes what the transaction sees. */
const hasReplayed = async (standby: Transaction, position: string, lsn: string, timeout: number): Promise<boolean> => {
    const status = await selected(standby, `WAIT FOR LSN '${lsn}' WITH (TIMEOUT ${Math.min(Math.max(1, Math.ceil(timeout)), LONGEST_WAIT)}, NO_THROW)`, []);
    return status !== 'timeout' && await selected(standby, 'SELECT wal_positions.is_reached($1)', [position]) === true;
};

/**
 * Read what was committed up to a position: on a standby once it has replayed it, else on the writer. The read sees one state of the database and cannot write.
 *
 * @param connect Begins a transaction at an address, as `(url) => clientAt(url).begin` does with Postgres.js.
 * @param position What `currentPosition` returned, `undefined` for a visitor who wrote nothing. Text that is no position reads on the writer.
 */
const readAfter = async <Begin extends BeginTransaction<Transaction>, Result>(
    connect: (url: string) => Begin,
    { poolUrl, readUrl }: Database,
    position: string | undefined,
    { timeout }: ReadOptions,
    read: (transaction: TransactionOf<Begin>) => Awaitable<Result>,
): Promise<Result> => {
    const readAt = async (url: string, isCurrent: (transaction: Transaction) => Awaitable<boolean>) => {
        const reads = new Array<Promise<Awaited<Result>>>();
        const failure = await Promise.try(() => connect(url)(async (transaction) => {
            await selected(transaction, 'SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY', []);
            if (!await isCurrent(transaction)) throw new Error('The standby is behind the position');
            const reading = Promise.try(read, transaction as never);
            reads.push(reading);
            await reading;
        })).then(() => new Error('The transaction ended before its callback ran'), (error: unknown) => error);
        return { reading: reads.at(-1), failure };
    };
    const { lsn } = /^\d+-\d+-(?<lsn>[\dA-F]{1,8}\/[\dA-F]{1,8})$/u.exec(position ?? '')?.groups ?? {};
    const isCurrent =
        readUrl === poolUrl ? undefined
        : position === undefined ? () => true
        : lsn === undefined ? undefined
        : (transaction: Transaction) => hasReplayed(transaction, position, lsn, timeout);
    const standby = isCurrent && await readAt(readUrl, isCurrent);
    if (standby?.reading) return standby.reading;
    const { reading, failure } = await readAt(poolUrl, () => true);
    if (reading === undefined) throw failure;
    return reading;
};

// --- [EXPORTS] -------------------------------------------------------------------------

export { type BeginTransaction, currentPosition, type Database, type IdleClient, readAfter, type ReadOptions, type Transaction, type TransactionOf };
