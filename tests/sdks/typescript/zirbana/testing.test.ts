import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { once } from 'node:events';
import { mkdtempDisposable, readFile, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { test, type TestContext } from 'node:test';
import { inspect } from 'node:util';
import { postgres } from 'zirbana';
import { type Child, Engine } from 'zirbana/engine';
import { fixture } from 'zirbana/testing';

// --- [FIXTURES] ------------------------------------------------------------------------

const TIMEOUT = { timeout: 30_000 };
const REFUSAL = { code: -32_603, message: 'lease busy', data: 'server' };
const reply = (id: number, answer: object) => `echo '${JSON.stringify({ jsonrpc: '2.0', id, ...answer })}'`;
const RELEASED = { result: null };
const READY = reply(0, { result: 'workbench' });
const lease = (handle: number, database: string, port = '5432') => ({
    result: { handle, values: { HOST: '127.0.0.1', PORT: port, USER: 'owner', PASSWORD: 'hush', DATABASE: database, URL: 'hush', POOL_URL: 'hush', READ_URL: 'hush', TLS: 'false' } },
});

const script = (turns: readonly string[]) => [
    '#!/bin/sh',
    turns.join(`\nread -r line && printf '%s\\n' "$line" >>requests\n`),
    'cat >>requests',
    `echo '{"params":"closed"}' >>requests`,
].join('\n');

const scriptEngine = async (context: TestContext, ...turns: readonly string[]) => {
    const { path, remove } = await mkdtempDisposable(`${tmpdir()}/fixtures-`);
    const executable = `${path}/engine`;
    await writeFile(executable, script(turns), { mode: 0o700 });
    const engine = new Engine({ directory: path, executable });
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

await test('siblings and a later fixture share one engine, and crossed replies reach their own requests', TIMEOUT, async (context) => {
    const crossed = `${reply(2, lease(41, 'second'))}; ${reply(1, lease(19, 'first'))}`;
    const { engine, requests, start } = await scriptEngine(context, READY, '', crossed, reply(3, RELEASED), reply(4, RELEASED), reply(5, lease(53, 'third')), reply(6, RELEASED));
    const [first, second] = await Promise.all([fixture(postgres(), { engine }), fixture(postgres(), { engine, instance: 'own' })]);
    assert.deepEqual([first.database, second.database], ['first', 'second']);
    await first[Symbol.asyncDispose]();
    await second[Symbol.asyncDispose]();
    await (await fixture(postgres(), { engine }))[Symbol.asyncDispose]();
    assert.equal(start.mock.callCount(), 1);
    const [shared, own] = [{ request: { postgres: {} } }, { request: { postgres: {} }, instance: 'own' }];
    assert.deepEqual(await requests(), [shared, own, { handle: 19 }, { handle: 41 }, shared, { handle: 53 }, 'closed']);
});

await Promise.all([
    { left: 'with a fixture it never released', asks: 'await fixture(postgres(), { engine });' },
    { left: 'after a request JSON cannot hold', asks: 'const cycle = { postgres: {} }; cycle.postgres.cycle = cycle; await assert.rejects(fixture(cycle, { engine }), TypeError);' },
].map(({ left, asks }) => test(`a program ends ${left}, and its engine with it`, TIMEOUT, async (context) => {
    const { engine, executable } = await scriptEngine(context, READY, reply(1, lease(19, 'studio')));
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

await test('a refused release can be repeated, and releases once however often it is asked', TIMEOUT, async (context) => {
    const { engine, requests } = await scriptEngine(context, READY, reply(1, lease(19, 'studio')), reply(2, { error: REFUSAL }), reply(3, RELEASED));
    const database = await fixture(postgres(), { engine });
    await assert.rejects(async () => { await database[Symbol.asyncDispose](); }, { name: 'FixtureError', ...REFUSAL });
    await Promise.all([database[Symbol.asyncDispose](), database[Symbol.asyncDispose]()]);
    assert.deepEqual((await requests()).slice(1), [{ handle: 19 }, { handle: 19 }, 'closed']);
});

await test('every request of a crowd is answered by an engine that reads late', TIMEOUT, async (context) => {
    const answer = JSON.stringify({ jsonrpc: '2.0', id: 0, ...lease(19, 'studio') }).replace('"id":0', '"id":\\1');
    const { engine } = await scriptEngine(context, `${READY}; sleep 0.3; exec sed -u 's/.*"id":\\([0-9]*\\).*/${answer}/'`);
    const source = postgres({ settings: { application_name: 'x'.repeat(4096) } });
    const databases = await Promise.all(Array.from({ length: 200 }, () => fixture(source, { engine })));
    await Promise.all(databases.map((database) => database[Symbol.asyncDispose]()));
});

await test('a leased database prints without its password', TIMEOUT, async (context) => {
    const { engine } = await scriptEngine(context, READY, reply(1, lease(19, 'studio')), reply(2, RELEASED));
    await using database = await fixture(postgres(), { engine });
    assert.equal(database.password, 'hush');
    assert.doesNotMatch(`${JSON.stringify(database)}${inspect(database)}`, /hush/u);
});

await Promise.all([
    { failed: 'refused', turns: [reply(1, { error: REFUSAL })], cause: /lease busy/u, asked: [] },
    { failed: 'unreadable', turns: [reply(1, lease(19, 'studio', '0')), reply(2, RELEASED)], cause: /PORT holds "0"/u, asked: [{ handle: 19 }] },
    { failed: 'unreadable and unreleased', turns: [reply(1, lease(19, 'studio', '0')), reply(2, { error: REFUSAL })], cause: /PORT holds "0".*lease busy/su, asked: [{ handle: 19 }] },
].map(({ failed, turns, cause, asked }) => test(`a fixture that is ${failed} reports its cause and keeps no database`, TIMEOUT, async (context) => {
    const { engine, requests } = await scriptEngine(context, READY, ...turns);
    await assert.rejects(fixture(postgres(), { engine }), (error) => cause.test(inspect(error)));
    assert.deepEqual((await requests()).slice(1), [...asked, 'closed']);
})));

await test('an engine that ends fails every waiting fixture by its status, and the next fixture starts another', TIMEOUT, async (context) => {
    const { engine, executable } = await scriptEngine(context, READY, '', 'exit 75');
    await Promise.all([1, 2].map(async () => { await assert.rejects(fixture(postgres(), { engine }), /status 75/u); }));
    await writeFile(executable, script([READY, reply(1, lease(19, 'studio')), reply(2, RELEASED)]));
    await using database = await fixture(postgres(), { engine });
    assert.equal(database.database, 'studio');
    await assert.rejects(fixture(postgres(), { engine: new Engine({ executable: `${executable}-absent` }) }), { code: 'ENOENT' });
});

await test('a fixture, a worker and a command name the lack of a free file descriptor', TIMEOUT, () => {
    const program = `
        import { openSync } from 'node:fs';
        import { Engine } from 'zirbana/engine';
        import { work } from 'zirbana/jobs';
        import { fixture } from 'zirbana/testing';
        const engine = new Engine({ executable: '/bin/sh' });
        const queue = { name: 'mail', role: 'receiver', url: 'postgres://mail', poolUrl: 'postgres://mail' };
        const hold = () => { for (;;) openSync('/dev/null'); };
        try { hold(); } catch {}
        for (const ask of [() => fixture({ postgres: {} }, { engine }), () => work(queue, () => {}, { engine }), () => engine.run([])]) await ask().catch((error) => { console.log(error.message); });
    `;
    const { status, stdout } = spawnSync('/bin/sh', ['-c', 'ulimit -n 64; exec "$0" "$@"', process.execPath, '--input-type=module', '--eval', program], { cwd: import.meta.dirname, encoding: 'utf8', timeout: 20_000 });
    assert.deepEqual([status, stdout.trimEnd().split('\n')], [0, ['spawn /bin/sh EMFILE', 'The worker of mail could not start: spawn /bin/sh EMFILE', 'spawn /bin/sh EMFILE']]);
});
