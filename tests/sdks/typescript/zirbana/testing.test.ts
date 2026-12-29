import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { once } from 'node:events';
import { mkdtempDisposable, readFile, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { test, type TestContext } from 'node:test';
import { inspect } from 'node:util';
import { postgres, queue } from 'zirbana';
import { connectionFields, type Queue, read, type Values } from 'zirbana/connections';
import { type Child, Engine } from 'zirbana/engine';
import { fixture, variables } from 'zirbana/testing';

// --- [FIXTURES] ------------------------------------------------------------------------

const TIMEOUT = { timeout: 30_000 };
const REFUSAL = { code: -32_603, message: 'lease busy', data: 'server' };
const reply = (id: number, answer: object) => `echo '${JSON.stringify({ jsonrpc: '2.0', id, ...answer })}'`;
const DONE = { result: null };
const databaseValues = (database: string, port = '5432') =>
    ({ HOST: '127.0.0.1', PORT: port, USER: 'owner', PASSWORD: 'hush', DATABASE: database, URL: 'hush', POOL_URL: 'hush', READ_URL: 'hush', TLS: 'false' });
const lease = (handle: number, database: string, port?: string) => ({ result: { handle, values: { resources: { resource: databaseValues(database, port) }, variables: {} } } });
const DATABASE = { key: 'db', request: { postgres: {} }, local: {}, read: (values: Values) => read('shop', ['', connectionFields.postgres], values) } as const;
const RECEIPTS = { key: 'receipts', request: { queue: { database: 'db' } }, local: {}, read: (values: Values) => read('shop', ['', connectionFields.queue], values) } as const;
const receiptValues = { STORE: 'postgres', URL: 'hush', POOL_URL: 'hush', NAME: 'receipts', TLS: 'false' };

const script = (turns: readonly string[]) => [
    '#!/bin/sh',
    ...turns.map((turn) => `read -r line && printf '%s\\n' "$line" >>requests\n${turn}`),
    'cat >>requests',
    `echo '{"params":"closed"}' >>requests`,
].join('\n');

const scriptEngine = async (context: TestContext, ...turns: readonly string[]) => {
    const { path, remove } = await mkdtempDisposable(`${tmpdir()}/fixtures-`);
    const executable = `${path}/engine`;
    await writeFile(executable, script(turns), { mode: 0o700 });
    const engine = new Engine({ directory: path, executable, environment: { LANG: 'C', TZ: 'UTC' } });
    const start = context.mock.method(engine, 'start');
    const stopEngine = async () => {
        const child = start.mock.calls.at(-1)?.result as Child | undefined;
        assert.ok(child);
        child.ref();
        child.stdin.destroy();
        if (child.exitCode === null) await once(child, 'exit');
    };
    context.after(async () => {
        if (start.mock.callCount() > 0) await stopEngine();
        await remove();
    });
    const requests = async () => {
        await stopEngine();
        return (await readFile(`${path}/requests`, 'utf8')).trimEnd().split('\n').map((line) => (JSON.parse(line) as { readonly params: unknown }).params);
    };
    return { engine, executable, requests, start };
};

// --- [TESTS] ---------------------------------------------------------------------------

await test('siblings and a later fixture of an equal engine share its process, and crossed replies reach their own requests', TIMEOUT, async (context) => {
    const crossed = `${reply(2, lease(41, 'second'))}; ${reply(1, lease(19, 'first'))}`;
    const { engine, requests, start } = await scriptEngine(context, '', crossed, reply(3, DONE), reply(4, DONE), reply(5, lease(53, 'third')), reply(6, DONE));
    const [first, second] = await Promise.all([fixture(postgres(), { engine }), fixture(postgres(), { engine, instance: 'own' })]);
    assert.deepEqual([first.database, second.database], ['first', 'second']);
    await first[Symbol.asyncDispose]();
    await second[Symbol.asyncDispose]();
    const equal = new Engine({ directory: engine.directory, executable: engine.executable, environment: { TZ: 'UTC', LANG: 'C' } });
    await (await fixture(postgres(), { engine: equal }))[Symbol.asyncDispose]();
    assert.equal(start.mock.callCount(), 1);
    const resources = [{ key: 'resource', request: { postgres: {} } }];
    assert.deepEqual(await requests(), [{ resources }, { resources, instance: 'own' }, { handle: 19 }, { handle: 41 }, { resources }, { handle: 53 }, 'closed']);
});

await Promise.all([
    { left: 'with a fixture it never released', asks: 'await fixture(postgres(), { engine });' },
    { left: 'after a request JSON cannot hold', asks: 'await assert.rejects(fixture(postgres({ settings: { work_mem: 1n } }), { engine }), TypeError);' },
].map(({ left, asks }) => test(`a program ends ${left}, and its engine with it`, TIMEOUT, async (context) => {
    const { engine, executable } = await scriptEngine(context, reply(1, lease(19, 'studio')));
    const program = `
        import assert from 'node:assert/strict';
        import { postgres } from 'zirbana';
        import { Engine } from 'zirbana/engine';
        import { fixture } from 'zirbana/testing';
        const [directory, executable] = process.argv.slice(1);
        const engine = new Engine({ directory, executable });
        ${asks}
    `;
    const { status } = spawnSync(process.execPath, ['--input-type=module', '--eval', program, String(engine.directory), executable], { cwd: import.meta.dirname, stdio: 'inherit', timeout: 20_000 });
    assert.equal(status, 0);
})));

await test('resources of one fixture reach the engine by their names, and each can be crashed and started alone', TIMEOUT, async (context) => {
    const leased = { result: { handle: 19, values: { resources: { db: databaseValues('studio'), receipts: receiptValues }, variables: {} } } };
    const { engine, requests } = await scriptEngine(context, reply(1, leased), reply(2, DONE), reply(3, DONE), reply(4, DONE));
    const [db, message] = [postgres({ extensions: ['pg_trgm'] }), { type: 'object' }] as const;
    await assert.rejects(fixture(queue({ database: db }), { engine }), TypeError);
    {
        await using shop = await fixture({ db, receipts: queue({ database: db, message }) }, { engine, instance: 'own' });
        const receipts: Queue = shop.receipts;
        assert.deepEqual([shop.db.database, receipts.name, receipts.message], ['studio', 'receipts', message]);
        await shop.db.crash();
        await shop.db.start();
    }
    assert.deepEqual(await requests(), [
        { resources: [{ key: 'db', request: { postgres: { extensions: ['pg_trgm'] } } }, { key: 'receipts', request: { queue: { database: 'db', message } } }], instance: 'own' },
        { handle: 19, action: { resource: 'db', operation: 'crash' } },
        { handle: 19, action: { resource: 'db', operation: 'start' } },
        { handle: 19 },
        'closed',
    ]);
});

await test('a resource stays what other resources refer to under any name a test gives it', TIMEOUT, async (context) => {
    const leased = { result: { handle: 19, values: { resources: { db: databaseValues('studio'), receipts: receiptValues }, variables: {} } } };
    const { engine, requests } = await scriptEngine(context, reply(1, leased), reply(2, DONE), reply(3, DONE));
    {
        await using shop = await fixture({ main: DATABASE, inbox: RECEIPTS }, { engine, instance: 'own' });
        assert.deepEqual([shop.main.database, shop.inbox.name], ['studio', 'receipts']);
        await shop.main.stop();
    }
    assert.deepEqual(await requests(), [
        { resources: [DATABASE, RECEIPTS].map(({ key, request, local }) => ({ key, request, local })), instance: 'own' },
        { handle: 19, action: { resource: 'db', operation: 'stop' } },
        { handle: 19 },
        'closed',
    ]);
});

await test('a running app gives its connections, addresses and variables, and any of its processes can be crashed', TIMEOUT, async (context) => {
    const environment = { ZIRBANA_DB_DATABASE: 'studio' };
    const leased = { resources: { db: databaseValues('studio') }, processes: { web: { URL: 'http://127.0.0.1:8080/' }, worker: {} }, variables: environment };
    const { engine, requests } = await scriptEngine(context, reply(1, { result: { handle: 19, values: leased } }), reply(2, DONE), reply(3, DONE));
    const app = {
        app: 'shop',
        resources: { db: DATABASE },
        processes: { web: { key: 'web', read: (values: Values) => ({ url: values['URL'] }) }, worker: { key: 'worker', read: () => ({}) } },
    } as const;
    {
        await using api = await fixture(app, { engine });
        assert.deepEqual([api.resources.db.database, api.processes.web.url, variables(api)], ['studio', 'http://127.0.0.1:8080/', environment]);
        // @ts-expect-error Other fixtures use this server too
        assert.equal(api.resources.db.crash, undefined);
        await api.processes.worker.crash();
    }
    assert.deepEqual(await requests(), [{ app: 'shop' }, { handle: 19, action: { process: 'worker', operation: 'crash' } }, { handle: 19 }, 'closed']);
});

await test('a test that is aborted stops waiting, and the lease it asked for is released once it is there', TIMEOUT, async (context) => {
    const { engine, requests } = await scriptEngine(context, `sleep 0.3; ${reply(1, lease(19, 'studio'))}`, reply(2, lease(20, 'studio')), reply(3, DONE), reply(4, DONE));
    await assert.rejects(fixture(postgres(), { engine, signal: AbortSignal.timeout(50) }), { name: 'TimeoutError' });
    await (await fixture(postgres(), { engine }))[Symbol.asyncDispose]();
    assert.deepEqual((await requests()).slice(2), [{ handle: 19 }, { handle: 20 }, 'closed']);
});

await test('a refused release is reported, and asked for once', TIMEOUT, async (context) => {
    const { engine, requests } = await scriptEngine(context, reply(1, lease(19, 'studio')), reply(2, { error: REFUSAL }));
    const database = await fixture(postgres(), { engine });
    const release = () => assert.rejects(async () => { await database[Symbol.asyncDispose](); }, { name: 'FixtureError', ...REFUSAL, message: 'lease busy (server)' });
    await release();
    await release();
    assert.deepEqual((await requests()).slice(1), [{ handle: 19 }, 'closed']);
});

await test('every request of a crowd is answered by an engine that reads late', TIMEOUT, async (context) => {
    const answer = JSON.stringify({ jsonrpc: '2.0', id: 0, ...lease(19, 'studio') }).replace('"id":0', '"id":\\1');
    const { engine } = await scriptEngine(context, `sleep 0.3; { printf '%s\\n' "$line"; cat; } | sed -u 's/.*"id":\\([0-9]*\\).*/${answer}/'`);
    const source = postgres({ settings: { application_name: 'x'.repeat(4096) } });
    const databases = await Promise.all(Array.from({ length: 200 }, () => fixture(source, { engine })));
    await Promise.all(databases.map((database) => database[Symbol.asyncDispose]()));
});

await test('a leased database prints without its password', TIMEOUT, async (context) => {
    const { engine } = await scriptEngine(context, reply(1, lease(19, 'studio')), reply(2, DONE));
    await using database = await fixture(postgres(), { engine });
    assert.equal(database.password, 'hush');
    assert.doesNotMatch(`${JSON.stringify(database)}${inspect(database)}`, /hush/u);
});

await Promise.all([
    { failed: 'refused', turns: [reply(1, { error: REFUSAL }), reply(2, lease(20, 'studio')), reply(3, DONE)], cause: /lease busy \(server\)/u, released: [] },
    { failed: 'unreadable', turns: [reply(1, lease(19, 'studio', '0')), reply(2, DONE), reply(3, lease(20, 'studio')), reply(4, DONE)], cause: /PORT holds "0"/u, released: [{ handle: 19 }] },
].map(({ failed, turns, cause, released }) => test(`a fixture that is ${failed} reports its cause, keeps no database and leaves the engine to the next one`, TIMEOUT, async (context) => {
    const { engine, requests } = await scriptEngine(context, ...turns);
    await assert.rejects(fixture(postgres(), { engine }), (error) => cause.test(inspect(error)));
    await (await fixture(postgres(), { engine }))[Symbol.asyncDispose]();
    const [asked, ...rest] = await requests();
    assert.deepEqual(rest, [...released, asked, { handle: 20 }, 'closed']);
})));

await test('an engine that ends fails every waiting fixture by its status, and the next fixture starts another', TIMEOUT, async (context) => {
    const { engine, executable } = await scriptEngine(context, '', 'exit 75');
    await Promise.all([1, 2].map(async () => { await assert.rejects(fixture(postgres(), { engine }), /status 75/u); }));
    await writeFile(executable, script([reply(1, lease(19, 'studio')), reply(2, DONE)]));
    await using database = await fixture(postgres(), { engine });
    assert.equal(database.database, 'studio');
    await assert.rejects(fixture(postgres(), { engine: new Engine({ executable: `${executable}-absent` }) }), { code: 'ENOENT' });
});

await test('a fixture, a worker and a command name the lack of a free file descriptor', TIMEOUT, () => {
    const program = `
        import { openSync } from 'node:fs';
        import { postgres } from 'zirbana';
        import { Engine } from 'zirbana/engine';
        import { work } from 'zirbana/jobs';
        import { fixture } from 'zirbana/testing';
        const engine = new Engine({ executable: '/bin/sh' });
        const queue = { name: 'mail', role: 'receiver', url: 'postgres://mail', poolUrl: 'postgres://mail' };
        const hold = () => { for (;;) openSync('/dev/null'); };
        try { hold(); } catch {}
        for (const ask of [() => fixture(postgres(), { engine }), () => work(queue, () => {}, { engine }), () => engine.run([])]) await ask().catch((error) => { console.log(error.message); });
    `;
    const { status, stdout } = spawnSync('/bin/sh', ['-c', 'ulimit -n 64; exec "$0" "$@"', process.execPath, '--input-type=module', '--eval', program], { cwd: import.meta.dirname, encoding: 'utf8', timeout: 20_000 });
    assert.deepEqual([status, stdout.trimEnd().split('\n')], [0, ['spawn /bin/sh EMFILE', 'The worker of mail could not start: spawn /bin/sh EMFILE', 'spawn /bin/sh EMFILE']]);
});
