import assert from 'node:assert/strict';
import { mkdir, mkdtempDisposable, readFile, writeFile } from 'node:fs/promises';
import { registerHooks } from 'node:module';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test, type TestContext } from 'node:test';
import { pathToFileURL } from 'node:url';
import { postgres } from '../../packages/javascript/zirbana/generated/zirbana.ts';
import { FixtureError, fixture, type RelationalDatabase } from '../../packages/javascript/zirbana/test.ts';

const peer = `#!/usr/bin/env node
import { appendFileSync } from 'node:fs';
import { createInterface } from 'node:readline';

const send = (id, result, error) => console.log(JSON.stringify({ jsonrpc: '2.0', id, result, error }));
const record = (event) => appendFileSync('requests', JSON.stringify(event) + '\\n');
const values = (database, port, tls) => ({
    HOST: 'localhost', PORT: port, USER: 'owner', PASSWORD: 'value', DATABASE: database,
    URL: 'direct/' + database, POOL_URL: 'pool/' + database, READ_URL: 'read/' + database, TLS: tls,
});
const grants = {
    first: { handle: 19, values: values('market', '15321', 'true') },
    sibling: { handle: 43, values: values('ledger', '25322', 'false') },
    generated: { handle: 41, values: values('projects', '25321', 'false') },
    refused: { handle: 37, values: values('broken', '0', 'false') },
    malformed: { handle: 31, values: null },
    separate: { handle: 19, values: values('warehouse', '35323', 'false') },
};
let delayed, busy = true;
const deadline = setTimeout(() => process.exit(70), 8_000);
deadline.unref();
record(['attached', ...process.argv.slice(2)]);
send(0, 'held');
for await (const line of createInterface({ input: process.stdin })) {
    const { jsonrpc, id, method, params } = JSON.parse(line);
    if (method === 'fixture') {
        const { structure } = params.request.postgres;
        record([jsonrpc, method, structure, params.instance]);
        if (structure === 'first') delayed = id;
        else {
            send(id, grants[structure]);
            if (structure === 'sibling') send(delayed, grants.first);
        }
    } else if (method === 'release') {
        record([jsonrpc, method, params.handle]);
        if (busy && params.handle === 19 && delayed !== undefined) {
            busy = false;
            send(id, undefined, { code: -32603, message: 'lease busy', data: { handle: 19 } });
        } else send(id, null);
    }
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

async function projects(context: TestContext) {
    const directory = await mkdtempDisposable(join(tmpdir(), 'fixtures-'));
    context.after(() => directory.remove());
    const root = directory.path;
    const primary = join(root, 'primary');
    const secondary = join(root, 'secondary');
    await Promise.all([mkdir(primary), mkdir(secondary)]);
    const program = join(root, 'peer.mjs');
    await writeFile(program, peer, { mode: 0o700 });
    const hooks = registerHooks({
        resolve: (name, context, next) => name === `@zirbana/cli-${process.platform}-${process.arch}/zirbana`
            ? { shortCircuit: true, url: pathToFileURL(program).href }
            : next(name, context),
    });
    context.after(() => { hooks.deregister(); });
    return { primary, secondary };
}

await test('a frozen generated reader retains its fields and redaction and frees a failed acquisition', { timeout: 10_000 }, async (context) => {
    const { primary } = await projects(context);
    const options = { directory: primary };
    const descriptor = { request: postgres({ structure: 'generated' }), read };
    await using db = await fixture(descriptor, options);
    assert.equal(db.name, 'projects');
    assert.equal(db.password, 'value');
    assert.equal(JSON.stringify(db), '{"name":"projects"}');
    assert.equal(Object.isFrozen(db), true);
    const refused = new RangeError('invalid port');
    await assert.rejects(fixture({
        request: postgres({ structure: 'refused' }),
        read: () => { throw refused; },
    }, options), refused);
    await db[Symbol.asyncDispose]();
    assert.deepEqual(await requests(primary), [
        ['attached', 'session', 'attach'],
        ['2.0', 'fixture', 'generated', null],
        ['2.0', 'fixture', 'refused', null],
        ['2.0', 'release', 37],
        ['2.0', 'release', 41],
    ]);
});

await test('fixture replies and releases stay with the requesting project and handle', { timeout: 10_000 }, async (context) => {
    const { primary, secondary } = await projects(context);
    const [market, ledger] = await Promise.all([
        fixture(postgres({ structure: 'first' }), { directory: primary, instance: 'shared' }),
        fixture(postgres({ structure: 'sibling' }), { directory: join(primary, '../primary') }),
    ]);
    await using first = market;
    await using sibling = ledger;
    await using separate = await fixture(postgres({ structure: 'separate' }), { directory: secondary, instance: 'own' });
    assert.deepEqual([first, sibling, separate].map((database) => connection(database)), [
        ['market', 'localhost', 15_321, 'owner', true, 'direct/market', 'pool/market', 'read/market'],
        ['ledger', 'localhost', 25_322, 'owner', false, 'direct/ledger', 'pool/ledger', 'read/ledger'],
        ['warehouse', 'localhost', 35_323, 'owner', false, 'direct/warehouse', 'pool/warehouse', 'read/warehouse'],
    ]);
    await assert.rejects(fixture(postgres({ structure: 'malformed' }), { directory: primary }), (error: unknown) => {
        assert.ok(error instanceof FixtureError && error.reason._tag === 'Unread');
        assert.deepEqual(JSON.parse(error.reason.line), { handle: 31, values: null });
        return true;
    });
    const dispose = first[Symbol.asyncDispose];
    await assert.rejects(Promise.resolve(dispose()), (error: unknown) => {
        assert.ok(error instanceof FixtureError);
        assert.deepEqual(error.reason, { _tag: 'Refused', code: -32603, message: 'lease busy', data: { handle: 19 } });
        return true;
    });
    await Promise.all([dispose(), dispose()]);
    await sibling[Symbol.asyncDispose]();
    await separate[Symbol.asyncDispose]();
    assert.deepEqual(await requests(primary), [
        ['attached', 'session', 'attach'],
        ['2.0', 'fixture', 'first', 'shared'],
        ['2.0', 'fixture', 'sibling', null],
        ['2.0', 'fixture', 'malformed', null],
        ['2.0', 'release', 31],
        ['2.0', 'release', 19],
        ['2.0', 'release', 19],
        ['2.0', 'release', 43],
    ]);
    assert.deepEqual(await requests(secondary), [
        ['attached', 'session', 'attach'],
        ['2.0', 'fixture', 'separate', 'own'],
        ['2.0', 'release', 19],
    ]);
});
