import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { once } from 'node:events';
import { test, type TestContext } from 'node:test';
import { setInterval } from 'node:timers';
import { inspect } from 'node:util';
import { postgres, queue } from 'zirbana';
import type { Queue } from 'zirbana/connections';
import { type Child, Engine } from 'zirbana/engine';
import { fixture, FixtureError, variables } from 'zirbana/testing';
import fixtures from '../../fixtures.json' with { type: 'json' };
import { type Exchange, scriptEngine } from './exchange.ts';

// --- [VALUES] --------------------------------------------------------------------------

const TIMEOUT = { timeout: 20_000 };
const SCENARIOS = fixtures as readonly (Exchange & { readonly name: string; readonly outcomes: readonly unknown[] })[];
const DATABASE = { HOST: '127.0.0.1', PORT: '5432', USER: 'owner', PASSWORD: 'hush', DATABASE: 'studio', URL: 'hush', POOL_URL: 'hush', READ_URL: 'hush', TLS: 'false' };
const LEASED = { resource: DATABASE };
const RESOURCES = [{ key: 'resource', request: { postgres: {} } }];

// --- [FIXTURES] ------------------------------------------------------------------------

const leased = (id: number, handle: number, resources: object = LEASED) => ({ jsonrpc: '2.0', id, result: { handle, values: { resources, variables: {} } } });

const done = (id: number) => ({ jsonrpc: '2.0', id, result: null });

const script = async (context: TestContext, exchange: Exchange) => {
    const { path, answers, engine } = await scriptEngine(context, exchange);
    const start = context.mock.method(engine, 'start');
    const requests = async () => {
        using _running = setInterval(() => {}, 1_000);
        await Promise.all(start.mock.calls.map(async ({ result }) => {
            const child = result as Child | undefined;
            if (child?.exitCode === null) await once(child, 'exit');
        }));
        return (await answers()).flat().map((line) => (line as { readonly params: unknown }).params);
    };
    return { path, engine, requests };
};

// --- [TESTS] ---------------------------------------------------------------------------

await Promise.all(SCENARIOS.map(({ name, outcomes, ...exchange }) => test(name, TIMEOUT, async (context) => {
    const { engine, requests } = await script(context, exchange);
    const lease = async (crashes: boolean): Promise<unknown> => {
        try {
            await using database = await fixture(postgres({ extensions: ['pg_trgm'] }), { engine, instance: 'own' });
            if (crashes) await database.crash();
            return { database: database.database, port: database.port, variables: variables(database) };
        } catch (error) {
            const first: unknown = error instanceof SuppressedError ? error.suppressed : error;
            if (first instanceof FixtureError) return { code: first.code, data: first.data ?? null };
            const cause = String(first);
            return cause.includes('PORT') ? 'unreadable' : cause.includes(`status ${exchange.status}`) ? 'ended' : first;
        }
    };
    assert.deepEqual([await lease(true), await lease(false)], outcomes);
    const acquire = { resources: [{ key: 'resource', request: { postgres: { extensions: ['pg_trgm'] } } }], instance: 'own' };
    const sent = exchange.turns.flatMap(({ worker }) => worker).map((line) => (line as { readonly params: unknown }).params);
    assert.deepEqual(await requests(), sent.length === 0 ? [acquire, acquire] : [acquire, ...sent]);
})));

await test('equal engines share one process, and replies in another order reach their own tests', TIMEOUT, async (context) => {
    const named = (name: string) => ({ resource: { ...DATABASE, DATABASE: name } });
    const { engine, requests } = await script(context, {
        turns: [
            { engine: [], worker: [null] },
            { engine: [leased(2, 41, named('second')), leased(1, 19, named('first'))], worker: [null] },
            { engine: [done(3)], worker: [null] },
            { engine: [done(4)], worker: [null] },
            { engine: [leased(5, 53)], worker: [null] },
            { engine: [done(6)], worker: [] },
        ],
    });
    const [first, second] = await Promise.all([fixture(postgres(), { engine }), fixture(postgres(), { engine, instance: 'own' })]);
    assert.deepEqual([first.database, second.database], ['first', 'second']);
    await first[Symbol.asyncDispose]();
    await second[Symbol.asyncDispose]();
    const equal = new Engine({ directory: engine.directory, executable: engine.executable });
    await (await fixture(postgres(), { engine: equal }))[Symbol.asyncDispose]();
    assert.deepEqual(await requests(), [{ resources: RESOURCES }, { resources: RESOURCES, instance: 'own' }, { handle: 19 }, { handle: 41 }, { resources: RESOURCES }, { handle: 53 }]);
});

await test('a test that is aborted stops waiting, and gives back what comes late', TIMEOUT, async (context) => {
    const { engine, requests } = await script(context, {
        turns: [
            { engine: [], worker: [null] },
            { engine: [leased(2, 20)], worker: [null] },
            { engine: [done(3), leased(1, 19)], worker: [null] },
            { engine: [done(4)], worker: [] },
        ],
    });
    const stop = new AbortController();
    const late = fixture(postgres(), { engine, signal: stop.signal });
    const next = await fixture(postgres(), { engine });
    stop.abort();
    await assert.rejects(late, { name: 'AbortError' });
    await next[Symbol.asyncDispose]();
    assert.deepEqual(await requests(), [{ resources: RESOURCES }, { resources: RESOURCES }, { handle: 20 }, { handle: 19 }]);
});

await Promise.all([
    { left: 'with a server it never gave back', turns: [{ engine: [leased(1, 19)], worker: [null] }], asks: 'await fixture(postgres(), { engine });' },
    { left: 'after a request JSON cannot hold', turns: [], asks: 'await assert.rejects(fixture(postgres({ settings: { work_mem: Number.NaN } }), { engine }), RangeError);' },
].map(({ left, turns, asks }) => test(`a program ends ${left}, and its engine with it`, TIMEOUT, async (context) => {
    const { path } = await script(context, { turns });
    const program = `
        import assert from 'node:assert/strict';
        import { postgres } from 'zirbana';
        import { Engine } from 'zirbana/engine';
        import { fixture } from 'zirbana/testing';
        const engine = new Engine({ directory: process.argv[1], executable: process.execPath });
        ${asks}
    `;
    const { status } = spawnSync(process.execPath, ['--input-type=module', '--eval', program, path], { cwd: import.meta.dirname, stdio: 'inherit', timeout: 10_000 });
    assert.equal(status, 0);
})));

await test('resources of one test reach the engine by their names, each can be crashed alone, and none prints its password', TIMEOUT, async (context) => {
    const receipts = { STORE: 'postgres', URL: 'hush', POOL_URL: 'hush', NAME: 'receipts', TLS: 'false' };
    const { engine, requests } = await script(context, { turns: [{ engine: [leased(1, 19, { db: DATABASE, receipts })], worker: [null] }, { engine: [done(2)], worker: [null] }, { engine: [done(3)], worker: [] }] });
    const [db, message] = [postgres(), { type: 'object' }] as const;
    await assert.rejects(fixture(queue({ database: db }), { engine }), TypeError);
    {
        await using shop = await fixture({ db, receipts: queue({ database: db, message }) }, { engine, instance: 'own' });
        const queued: Queue = shop.receipts;
        assert.deepEqual([shop.db.database, queued.name, queued.message], ['studio', 'receipts', message]);
        assert.doesNotMatch(`${JSON.stringify(shop)}${inspect(shop)}`, /hush/u);
        await shop.db.crash();
    }
    assert.deepEqual(await requests(), [
        { resources: [{ key: 'db', request: { postgres: {} } }, { key: 'receipts', request: { queue: { database: 'db', message } } }], instance: 'own' },
        { handle: 19, action: { resource: 'db', operation: 'crash' } },
        { handle: 19 },
    ]);
});
