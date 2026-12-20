import assert from 'node:assert/strict';
import { mkdtempDisposable, readFile, writeFile } from 'node:fs/promises';
import { registerHooks } from 'node:module';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { pathToFileURL } from 'node:url';
import { postgres } from '../../packages/javascript/zirbana/generated/zirbana.ts';
import { FixtureError, fixture } from '../../packages/javascript/zirbana/test.ts';

test('one attachment releases a malformed assignment and retries only its refused lease', { timeout: 10_000 }, async (context) => {
    await using directory = await mkdtempDisposable(join(tmpdir(), 'fixtures-'));
    const program = join(directory.path, 'peer.mjs');
    await writeFile(program, `#!/usr/bin/env node
import { appendFileSync } from 'node:fs';
import { createInterface } from 'node:readline';

const send = (id, result, error) => console.log(JSON.stringify({ jsonrpc: '2.0', id, result, error }));
const credentials = { HOST: 'localhost', PORT: '5432', USER: 'owner', PASSWORD: 'value', DATABASE: 'db', URL: 'primary', POOL_URL: 'pool', READ_URL: 'reader', TLS: 'false' };
let next = 0, busy = true;
send(0, 'held');
for await (const line of createInterface({ input: process.stdin })) {
    const { id, method, params } = JSON.parse(line);
    if (method === 'fixture') {
        const handle = ++next;
        send(id, { handle, values: handle === 2 ? null : credentials });
    } else {
        appendFileSync('released', String(params.handle) + '\\n');
        if (busy && params.handle === 1) {
            busy = false;
            send(id, undefined, { code: -32603, message: 'busy' });
        } else send(id, null);
    }
}
`, { mode: 0o700 });
    const hooks = registerHooks({
        resolve: (name, context, next) => name === `@zirbana/cli-${process.platform}-${process.arch}/zirbana`
            ? { shortCircuit: true, url: pathToFileURL(program).href }
            : next(name, context),
    });
    context.after(() => hooks.deregister());
    const acquire = () => fixture(postgres(), { directory: directory.path });
    const first = await acquire();
    await assert.rejects(acquire(), (error) => error instanceof FixtureError && error.reason._tag === 'Unread');
    await using sibling = await acquire();
    const dispose = first[Symbol.asyncDispose];
    await assert.rejects(dispose(), (error) => error instanceof FixtureError && error.reason._tag === 'Refused' && error.reason.code === -32603);
    await Promise.all([dispose(), dispose()]);
    await sibling[Symbol.asyncDispose]();
    assert.equal(await readFile(join(directory.path, 'released'), 'utf8'), '2\n1\n1\n3\n');
});
