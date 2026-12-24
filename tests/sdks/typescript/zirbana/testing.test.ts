import assert from 'node:assert/strict';
import { mkdir, mkdtempDisposable, readFile, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test, type TestContext } from 'node:test';
import { inspect } from 'node:util';
import { postgres } from 'zirbana';
import { Engine } from 'zirbana/engine';
import { FixtureError, fixture, type RelationalDatabase } from 'zirbana/testing';

// --- [FIXTURES] ------------------------------------------------------------------------

const peer = `#!/usr/bin/env node
import { appendFileSync } from 'node:fs';
import { createInterface } from 'node:readline';

const send = (id, result, error) => console.log(JSON.stringify({ jsonrpc: '2.0', id, result, error }));
const record = (...event) => appendFileSync('requests', JSON.stringify(event) + '\\n');
const values = (database, port, tls) => ({
    HOST: 'localhost', PORT: port, USER: 'owner', PASSWORD: 'value', DATABASE: database,
    URL: 'direct/' + database, POOL_URL: 'pool/' + database, READ_URL: 'read/' + database, TLS: tls,
});
const allocations = {
    first: { handle: 19, values: values('market', '15321', 'true') },
    sibling: { handle: 43, values: values('ledger', '25322', 'false') },
    generated: { handle: 41, values: values('projects', '25321', 'false') },
    refused: { handle: 37, values: values('broken', '0', 'false') },
    malformed: { handle: 47, values: { PORT: 5432 } },
    separate: { handle: 19, values: values('warehouse', '35323', 'false') },
};
let delayed, busy = true;
setTimeout(() => process.exit(70), 8_000).unref();
record('attached', ...process.argv.slice(2));
send(0, 'held');
for await (const line of createInterface({ input: process.stdin })) {
    const { id, method, params } = JSON.parse(line);
    if (method === 'release') {
        record(method, params.handle);
        if (busy && params.handle === 19 && delayed !== undefined) {
            busy = false;
            send(id, undefined, { code: -32603, message: 'lease busy', data: { handle: 19 } });
        } else send(id, null);
        continue;
    }
    const { structure } = params.request.postgres;
    record(method, structure, params.instance);
    if (structure === 'ending') process.exit(75);
    if (structure === 'first') delayed = id;
    else send(id, allocations[structure]);
    if (structure === 'sibling') send(delayed, allocations.first);
}
`;

const requests = async (project: string): Promise<unknown[]> =>
    (await readFile(join(project, 'requests'), 'utf8')).trimEnd().split('\n').map((line): unknown => JSON.parse(line));

const read = (values: Readonly<Record<string, string>>) => Object.freeze(Object.defineProperty(
    { name: values['DATABASE'], password: values['PASSWORD'] }, 'toJSON', { value: () => ({ name: values['DATABASE'] }) },
));

const connection = (database: RelationalDatabase) => [
    database.database, database.host, database.port, database.user, database.tls, database.url, database.poolUrl, database.readUrl,
];

const projects = async (context: TestContext, ...names: readonly string[]) => {
    const { path, remove } = await mkdtempDisposable(join(tmpdir(), 'fixtures-'));
    context.after(remove);
    const executable = join(path, 'peer.mjs');
    await writeFile(executable, peer, { mode: 0o700 });
    return Promise.all(names.map(async (name) => {
        const directory = join(path, name);
        await mkdir(directory);
        return { directory, engine: new Engine({ directory, executable }) };
    }));
};

// --- [TESTS] ---------------------------------------------------------------------------

await test('a frozen generated reader keeps its fields and refused values release their database', { timeout: 10_000 }, async (context) => {
    const [{ directory, engine }] = await projects(context, 'primary');
    await using db = await fixture({ request: postgres({ structure: 'generated' }), read }, { engine });
    assert.deepEqual([db.name, db.password, JSON.stringify(db), Object.isFrozen(db)], ['projects', 'value', '{"name":"projects"}', true]);
    const refused = new RangeError('invalid port');
    await assert.rejects(fixture({ request: postgres({ structure: 'refused' }), read: () => { throw refused; } }, { engine }), refused);
    await assert.rejects(fixture(postgres({ structure: 'refused' }), { engine }), /PORT holds "0", not a port/u);
    await assert.rejects(fixture(postgres({ structure: 'malformed' }), { engine }), /invalid fixture values/u);
    await db[Symbol.asyncDispose]();
    assert.deepEqual(await requests(directory), [
        ['attached', 'internal', 'hold'],
        ['fixture', 'generated', null],
        ['fixture', 'refused', null],
        ['release', 37],
        ['fixture', 'refused', null],
        ['release', 37],
        ['fixture', 'malformed', null],
        ['release', 47],
        ['release', 41],
    ]);
});

await test('fixtures of one engine share its process, and each release reaches its own database', { timeout: 10_000 }, async (context) => {
    const [primary, secondary] = await projects(context, 'primary', 'secondary');
    const { engine } = primary;
    const [first, sibling, separate] = await Promise.all([
        fixture(postgres({ structure: 'first' }), { engine, instance: 'shared' }),
        fixture(postgres({ structure: 'sibling' }), { engine }),
        fixture(postgres({ structure: 'separate' }), { engine: secondary.engine, instance: 'own' }),
    ]);
    assert.deepEqual([first, sibling, separate].map((database) => connection(database)), [
        ['market', 'localhost', 15_321, 'owner', true, 'direct/market', 'pool/market', 'read/market'],
        ['ledger', 'localhost', 25_322, 'owner', false, 'direct/ledger', 'pool/ledger', 'read/ledger'],
        ['warehouse', 'localhost', 35_323, 'owner', false, 'direct/warehouse', 'pool/warehouse', 'read/warehouse'],
    ]);
    assert.doesNotMatch(`${JSON.stringify(first)}${inspect(first)}`, /value|direct|pool\/|read\//u);
    await assert.rejects(Promise.resolve(first[Symbol.asyncDispose]()), (error: unknown) => {
        assert.ok(error instanceof FixtureError);
        assert.deepEqual([error.message, error.code, error.data], ['lease busy', -32_603, { handle: 19 }]);
        return true;
    });
    await Promise.all([first[Symbol.asyncDispose](), first[Symbol.asyncDispose]()]);
    await Promise.all([sibling[Symbol.asyncDispose](), separate[Symbol.asyncDispose]()]);
    assert.deepEqual(await requests(primary.directory), [
        ['attached', 'internal', 'hold'],
        ['fixture', 'first', 'shared'],
        ['fixture', 'sibling', null],
        ['release', 19],
        ['release', 19],
        ['release', 43],
    ]);
    assert.deepEqual(await requests(secondary.directory), [['attached', 'internal', 'hold'], ['fixture', 'separate', 'own'], ['release', 19]]);
});

await test('a fixture asked of an ended engine names its exit, and the next one starts another', { timeout: 10_000 }, async (context) => {
    const [{ directory, engine }] = await projects(context, 'primary');
    await assert.rejects(fixture(postgres({ structure: 'ending' }), { engine }), /status 75/u);
    await using db = await fixture(postgres({ structure: 'generated' }), { engine });
    assert.equal(db.database, 'projects');
    await assert.rejects(fixture(postgres(), { engine: new Engine({ executable: join(directory, 'absent') }) }), { code: 'ENOENT' });
});
