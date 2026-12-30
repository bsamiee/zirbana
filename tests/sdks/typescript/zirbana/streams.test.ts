import assert from 'node:assert/strict';
import { EventEmitter } from 'node:events';
import { test } from 'node:test';
import { setImmediate } from 'node:timers/promises';
import { type RecordOptions, records, type SessionClient, streamCursor, type StreamItem } from 'zirbana/jobs';
import contract from '../../streams.json' with { type: 'json' };

// --- [TYPES] ---------------------------------------------------------------------------

interface Page {
    readonly after: string;
    readonly answer?: unknown;
    readonly is_late?: boolean | undefined;
    readonly fails?: string | undefined;
}

interface Row extends Pick<RecordOptions, 'after' | 'from'> {
    readonly name: string;
    readonly begins?: { readonly from_start: boolean; readonly at_position: number | null; readonly cursor: string } | undefined;
    readonly keepalive_milliseconds?: number | undefined;
    readonly pages: readonly Page[];
    readonly events: readonly unknown[];
    readonly fails?: string | undefined;
}

// --- [VALUES] --------------------------------------------------------------------------

const TIMEOUT = { timeout: 20_000 };
const { stream: { pool_url: poolUrl, ...fields }, channel } = contract;
const stream = { ...fields, poolUrl };
const record = { cursor: 'g/8', position: 8, id: 'a', key: null, sent: '2026-12-24T08:00:01Z', headers: {}, payload: 1 };

// --- [FIXTURES] ------------------------------------------------------------------------

/** What PostgreSQL answers about a stream. A late page comes after a read found nothing, with a notification. */
const createServer = (pages: readonly Page[], begins?: Row['begins']) => {
    const late = new Set(pages.filter((page) => page.is_late === true));
    const notifications = new EventEmitter();
    const statements: string[] = [];
    const answer = async (text: string, parameters: readonly (string | null)[]): Promise<unknown> => {
        statements.push(text);
        await setImmediate();
        if (text.includes('jobs.channel')) return channel;
        if (text.includes('jobs.stream_cursor')) {
            assert.deepEqual(parameters, [stream.name, String(begins?.from_start), begins?.at_position?.toString() ?? null]);
            return begins?.cursor;
        }
        const page = pages.find(({ after }) => text.includes('jobs.records') && after === parameters[1]);
        if (page?.fails !== undefined) throw Object.assign(new Error('terminating connection'), { code: page.fails });
        if (page !== undefined && !late.delete(page)) return typeof page.answer === 'string' ? page.answer : JSON.stringify(page.answer);
        if (page !== undefined) void setImmediate().then(() => { notifications.emit('notification', { channel }); });
        return '{"records":[]}';
    };
    return { answer, notifications, statements };
};

type Server = ReturnType<typeof createServer>;

type Reader = ReturnType<typeof records>;

const connectPostgres = ({ answer, notifications }: Server): SessionClient => ({
    unsafe: async (text, parameters) => [{ value: await answer(text, parameters) }],
    listen: async (name, notify, start) => {
        assert.equal(name, channel);
        const receive = (): void => { notify(name); };
        notifications.on('notification', receive);
        await setImmediate();
        start();
        return { unlisten: async () => { await setImmediate(notifications.off('notification', receive)); } };
    },
});

/** Client of `pg`, which takes no second query while one runs from version 9 on. */
const connectPg = ({ answer, notifications }: Server): SessionClient => {
    const running = new Set<string>();
    return Object.assign(notifications, {
        query: async (text: string, parameters: readonly (string | null)[]) => {
            assert.deepEqual([...running], [], `${text} was sent beside another query`);
            running.add(text);
            try {
                return { rows: [{ value: await answer(text, parameters) }] };
            } finally {
                running.delete(text);
            }
        },
    });
};

const countListeners = ({ notifications }: Server): readonly number[] => ['notification', 'error', 'end'].map((event) => notifications.listenerCount(event));

const show = ({ done, value }: IteratorResult<StreamItem, void>): unknown => {
    if (done) return 'done';
    const { cursor, kind, ...content } = value;
    return { [kind]: cursor, ...content, ...'sent' in content && { sent: content.sent.toISOString() } };
};

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CONTRACT]

await Promise.all([connectPostgres, connectPg].flatMap((connect) => (contract.reads as readonly Row[]).map(({ name, after, from, begins, keepalive_milliseconds: keepalive, pages, events, fails }) =>
    test(`${name} (${connect.name})`, TIMEOUT, async () => {
        const server = createServer(pages, begins);
        const reader = records(connect(server), stream, { after, from, keepalive });
        assert.deepEqual(await Array.fromAsync(events, async () => show(await reader.next())), events);
        if (fails === undefined) await reader.return();
        else await assert.rejects(reader.next(), { code: fails });
        assert.deepEqual(countListeners(server), [0, 0, 0], 'the last reader ends the session');
    }))));

// --- [SESSIONS]

await test('readers of one client share its session and the query for what comes next', TIMEOUT, async () => {
    const server = createServer([{ after: 'g/7', is_late: true, answer: { records: [record] } }]);
    const client = connectPg(server);
    const readers = Array.from({ length: 20 }, () => records(client, stream, { after: 'g/7' }));
    const read = () => Promise.all(readers.map(async (reader) => show(await reader.next())));
    assert.deepEqual(await read(), readers.map(() => ({ keepalive: 'g/7' })));
    assert.partialDeepStrictEqual(await read(), readers.map(() => ({ record: 'g/8', id: 'a' })));
    await Promise.all(readers.map((reader) => reader.return()));
    await setImmediate();
    assert.deepEqual(server.statements.map((text) => /UNLISTEN|LISTEN|jobs\.\w+/u.exec(text)?.[0]), ['jobs.channel', 'LISTEN', 'jobs.records', 'jobs.records', 'UNLISTEN']);
});

await Promise.all([
    { name: 'a client that goes away', end: (reader: Reader) => reader.return() },
    {
        name: 'a program that stops',
        end: async (_reader: Reader, stopping: AbortController) => {
            stopping.abort();
            await setImmediate();
        },
    },
].flatMap(({ name, end }) => [
    test(`${name} ends its reader while it waits for a record`, TIMEOUT, async () => {
        const server = createServer([]);
        const stopping = new AbortController();
        const reader = records(connectPostgres(server), stream, { after: 'g/7', signal: stopping.signal });
        await reader.next();
        const waiting = reader.next();
        await setImmediate();
        await end(reader, stopping);
        assert.deepEqual([await waiting, server.notifications.listenerCount('notification')], [{ done: true, value: undefined }, 0]);
    }),
    ...['jobs.channel', 'jobs.stream_cursor', 'jobs.records'].map((silent) => test(`${name} does not wait for a server that is silent at ${silent}`, TIMEOUT, async () => {
        const server = createServer([], { from_start: false, at_position: null, cursor: 'g/7' });
        const asked = Promise.withResolvers<void>();
        const answer: Server['answer'] = (text, parameters) => {
            if (!text.includes(silent)) return server.answer(text, parameters);
            asked.resolve();
            return new Promise(() => {});
        };
        const stopping = new AbortController();
        const reader = records(connectPostgres({ ...server, answer }), stream, { signal: stopping.signal });
        const waiting = reader.next();
        await asked.promise;
        await end(reader, stopping);
        assert.deepEqual([await waiting, server.notifications.listenerCount('notification')], [{ done: true, value: undefined }, 0]);
    })),
]));

await test('a program that stops leaves the rest of a page to the copy that answers next, and opens no reader any more', TIMEOUT, async () => {
    const server = createServer([{ after: 'g/7', answer: { records: [record, { ...record, cursor: 'g/9', position: 9 }] } }]);
    const client = connectPostgres(server);
    const stopping = new AbortController();
    const options = { after: 'g/7', signal: stopping.signal };
    const reader = records(client, stream, options);
    assert.partialDeepStrictEqual(show(await reader.next()), { record: 'g/8' });
    stopping.abort();
    assert.equal(show(await reader.next()), 'done');
    const asked = server.statements.length;
    assert.equal(show(await records(client, stream, options).next()), 'done');
    assert.deepEqual([server.statements.length, server.notifications.listenerCount('notification')], [asked, 0]);
});

await test('readers at different places of a stream take turns on one client', TIMEOUT, async () => {
    const client = connectPg(createServer([]));
    const readers = ['g/6', 'g/7'].map((after) => records(client, stream, { after }));
    assert.deepEqual(await Promise.all(readers.map(async (reader) => show(await reader.next()))), [{ keepalive: 'g/6' }, { keepalive: 'g/7' }]);
    await Promise.all(readers.map((reader) => reader.return()));
});

await test('a client that comes back while its former reader still opens the session goes on hearing of records', TIMEOUT, async () => {
    const server = createServer([]);
    const client = connectPg(server);
    const former = records(client, stream, { after: 'g/7' });
    await Promise.all([former.next(), former.return()]);
    const reader = records(client, stream, { after: 'g/7' });
    assert.deepEqual(show(await reader.next()), { keepalive: 'g/7' });
    assert.deepEqual(server.statements.filter((text) => text.startsWith('UNLISTEN')), []);
    await reader.return();
    await setImmediate();
    assert.equal(server.statements.at(-1), `UNLISTEN "${channel}"`);
});

await test('a client that may not listen fails its reader and keeps no listener', TIMEOUT, async () => {
    const server = createServer([]);
    const refusal = new Error('permission denied');
    const client = connectPg({ ...server, answer: (text, parameters) => (text.startsWith('LISTEN') ? Promise.reject(refusal) : server.answer(text, parameters)) });
    await assert.rejects(records(client, stream).next(), (error: unknown) => error === refusal);
    assert.deepEqual(countListeners(server), [0, 0, 0]);
});

await test('a session that ends fails the readers that wait on it with the error of the driver, and the next reader opens another', TIMEOUT, async () => {
    const server = createServer([]);
    const client = connectPg(server);
    const reader = records(client, stream, { after: 'g/7' });
    await reader.next();
    const waiting = reader.next();
    await setImmediate();
    const cut = Object.assign(new Error('terminating connection due to administrator command'), { code: '57P01' });
    server.notifications.emit('error', cut);
    server.notifications.emit('error', new Error('Connection terminated unexpectedly'));
    server.notifications.emit('end');
    await assert.rejects(waiting, (error: unknown) => error === cut);
    assert.deepEqual(countListeners(server), [0, 0, 0]);
    const next = records(client, stream, { after: 'g/7' });
    assert.deepEqual(show(await next.next()), { keepalive: 'g/7' });
    await next.return();
});

// --- [VALUES]

await test('a record arrives with every digit, and a position no number holds, a keepalive without a pause and a cursor taken in a transaction are refused before the server is asked', TIMEOUT, async () => {
    const text = '{"records":[{"cursor":"g/9007199254740993","position":9007199254740993,"id":"a","key":null,"sent":"2026-12-24T08:00:01Z","headers":{},"payload":[9007199254740993]}]}';
    const server = createServer([{ after: 'g/7', answer: text }], { from_start: false, at_position: null, cursor: 'g/7' });
    const client = connectPostgres(server);
    const reader = records(client, stream, { after: await streamCursor(client, stream) });
    assert.partialDeepStrictEqual((await reader.next()).value, { position: 9_007_199_254_740_993n, payload: [9_007_199_254_740_993n] });
    await reader.return();
    const asked = server.statements.length;
    await assert.rejects(streamCursor(client, stream, 2 ** 53), RangeError);
    await assert.rejects(streamCursor(Object.assign(connectPg(server), { getTransactionStatus: () => 'T' }), stream), TypeError);
    for (const keepalive of [0, -1, Number.NaN]) assert.throws(() => records(client, stream, { keepalive }), RangeError);
    assert.equal(server.statements.length, asked);
});
