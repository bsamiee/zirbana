import assert from 'node:assert/strict';
import { test } from 'node:test';
import { type BeginTransaction, currentPosition, readAfter, type Transaction } from 'zirbana/replication';
import contract from '../../replication.json' with { type: 'json' };

// --- [TYPES] ---------------------------------------------------------------------------

interface Row {
    readonly name: string;
    readonly is_alone?: boolean | undefined;
    readonly after: string | null;
    readonly standby?: { readonly wait?: string; readonly is_reached?: boolean; readonly fails?: string } | null | undefined;
    readonly on: keyof typeof contract.database;
}

// --- [VALUES] --------------------------------------------------------------------------

const { database, position, lsn } = contract;
const TIMEOUT = { timeout: 500 };
const urlsOf = (isAlone = false) => ({ poolUrl: database.pool_url, readUrl: isAlone ? database.pool_url : database.read_url });

// --- [FIXTURES] ------------------------------------------------------------------------

const refuse = (code: string): never => { throw Object.assign(new Error('refused'), { code }); };

const createConnect = ({ standby }: Pick<Row, 'standby'>) => (url: string): BeginTransaction<Transaction & { readonly url: string }> => async (effect) => {
    if (url === database.read_url && standby === null) refuse('ECONNREFUSED');
    if (url === database.read_url && standby === undefined) assert.fail('the standby was asked');
    const statements: string[] = [];
    const answer = (text: string, parameters: readonly (string | null)[]): unknown => {
        statements.push(text);
        if (text.startsWith('SET TRANSACTION')) return undefined;
        if (text.startsWith('WAIT')) return text.includes(`'${lsn}'`) && standby?.fails === undefined ? standby?.wait : refuse(standby?.fails ?? '22P02');
        return text.includes('wal_positions.is_reached') && parameters[0] === position ? standby?.is_reached : refuse('42601');
    };
    await effect({ url, query: (text, parameters) => Promise.try(() => ({ rows: [{ value: answer(text, parameters) }] })) });
    assert.match(statements[0] ?? '', /^SET TRANSACTION .*READ ONLY$/u);
};

// --- [TESTS] ---------------------------------------------------------------------------

await Promise.all(contract.positions.map(({ name, is_alone: isAlone, position: expected }) => test(name, async () => {
    const query = (text: string) => Promise.try(() => ({ rows: [{ value: text.includes('wal_positions.current') && isAlone !== true ? position : refuse('3F000') }] }));
    assert.equal(await currentPosition({ query }, urlsOf(isAlone)), expected);
})));

await Promise.all((contract.reads as readonly Row[]).map(({ name, is_alone: isAlone, after, standby, on }) => test(name, async () => {
    const url = await readAfter(createConnect({ standby }), urlsOf(isAlone), after ?? undefined, TIMEOUT, (transaction) => transaction.url);
    assert.equal(url, database[on]);
})));

await test('a read that fails on the standby is told to its caller and not repeated on the writer', async () => {
    const reads: string[] = [];
    const failure = new RangeError('no such upload');
    await assert.rejects(readAfter(createConnect({ standby: { wait: 'success', is_reached: true } }), urlsOf(), position, TIMEOUT, ({ url }) => {
        reads.push(url);
        throw failure;
    }), (error: unknown) => error === failure);
    assert.deepEqual(reads, [database.read_url]);
});

await test('a writer that cannot be reached either fails the read with its own reason', async () => {
    const connect = (url: string): BeginTransaction<Transaction> => () => Promise.reject(new Error(url));
    await assert.rejects(readAfter(connect, urlsOf(), position, TIMEOUT, () => null), new Error(database.pool_url));
});

await test('a position is refused to a client that has not committed, also where no standby shows the mistake', async () => {
    const query = () => Promise.resolve({ rows: [{ value: position }] });
    const inside = (status: string) => ({ query, getTransactionStatus: () => status });
    await Promise.all(['T', 'E'].map((status) => assert.rejects(currentPosition(inside(status), urlsOf(true)), TypeError)));
    assert.equal(await currentPosition(inside('I'), urlsOf()), position);
    // @ts-expect-error a transaction of Postgres.js, which has savepoints
    await assert.rejects(currentPosition({ query, savepoint: query }, urlsOf(true)), TypeError);
});
