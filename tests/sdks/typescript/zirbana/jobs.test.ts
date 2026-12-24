import assert from 'node:assert/strict';
import { on, once } from 'node:events';
import { mkdtempDisposable, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { Readable } from 'node:stream';
import { test, type TestContext } from 'node:test';
import { setImmediate } from 'node:timers/promises';
import { Engine } from 'zirbana/engine';
import { work, type Job, type WorkOptions } from 'zirbana/jobs';

// --- [TYPES] ---------------------------------------------------------------------------

interface Connection extends WorkOptions {
    readonly transport?: (source: Readable) => AsyncIterable<Buffer>;
}

interface Instruction {
    readonly text?: string;
    readonly hangup?: true;
    readonly status?: number;
}

// --- [FIXTURES] ------------------------------------------------------------------------

const peer = `#!/usr/bin/env node
import { closeSync } from 'node:fs';
import { createInterface } from 'node:readline';

createInterface({ input: process.stdin }).on('line', (line) => process.send(JSON.parse(line)));
process.on('message', ({ text, hangup, status }) => {
    if (text !== undefined) process.stdout.write(text);
    if (hangup) process.stdin.once('close', () => {
        closeSync(0);
        process.send('hung up');
    }).destroy();
    if (status !== undefined) process.exit(status);
});
`;

const queue = { store: 'postgres', name: 'uploads', url: 'postgres://media@db/media', poolUrl: 'postgres://media@pool/media', role: 'receiver' } as const;
const opening = { source: { queue: { store: 'postgres', name: 'uploads', url: 'postgres://media@db/media', pool_url: 'postgres://media@pool/media' } } };

const delivered = `{"work":{"id":"9007199254740993","delivery":"01a2127a-5c3e-7c01-9d6f-2f1b3c4d5e6f","attempt":2,"enqueued":"2026-11-24T03:00:00.123456789Z","headers":{"𐍈":"north\u2028south\u2029","note":"first\\r\\nsecond"},"payload":{"title":"one\u2028two\u2029three 𐍈","lines":["a\\r\\nb",null,true,-0.5,{"\u2028":[]}]}}}\n`;
const opened = '{"work":{"id":"9007199254740993","delivery":"01a2127a-5c3e-7c01-9d6f-2f1b3c4d5e6f","attempt":2,"enqueued":"2026-11-24T03:00:00Z","headers":{},"payload":null}}\n';
const superseded = '{"cancel":{"id":"9007199254740993","delivery":"01a2127a-1111-7c01-9d6f-2f1b3c4d5e6f","attempt":1,"reason":"lost"}}\n';
const cancelled = '{"cancel":{"id":"9007199254740993","delivery":"01a2127a-5c3e-7c01-9d6f-2f1b3c4d5e6f","attempt":2,"reason":"timeout"}}\n';
const acknowledged = '"shutdown"\n';

const connected = async (context: TestContext, handler: Parameters<typeof work>[1], { transport, ...options }: Connection = {}) => {
    const { path, remove } = await mkdtempDisposable(join(tmpdir(), 'jobs-'));
    context.after(remove);
    const executable = join(path, 'peer.mjs');
    await writeFile(executable, peer, { mode: 0o700 });
    const engine = new Engine({ executable });
    const started = Promise.withResolvers<ReturnType<Engine['start']>>();
    context.mock.method(engine, 'start', (args: readonly string[], { stdio }: { readonly stdio: readonly ('pipe' | 'inherit')[] }) => {
        const child = Engine.prototype.start.call(engine, args, { stdio: [...stdio, 'ipc'] });
        if (transport !== undefined && child.stdout !== null) child.stdout = Readable.from(transport(child.stdout), { objectMode: false, highWaterMark: 1 });
        started.resolve(child);
        return child;
    });
    const finished = work(queue, handler, { ...options, engine });
    const child = await started.promise;
    context.after(() => child.kill('SIGKILL'));
    const messages = on(child, 'message', { close: ['disconnect'] });
    return {
        child,
        finished,
        closed: once(child, 'close'),
        send: (instruction: Instruction) => child.send(instruction),
        next: async (): Promise<unknown> => {
            const { done, value } = await messages.next();
            return done === true ? finished : value[0];
        },
        rest: () => Array.fromAsync(messages, ([message]: unknown[]) => message),
    };
};

const outcome = (finished: Promise<void>) => finished.then(() => 'resolved', (error: unknown) => {
    assert.ok(error instanceof Error);
    const { message, cause } = error;
    return `rejected for ${/status \d+/u.exec(message)?.[0] ?? message}${cause instanceof Error ? ` after ${cause.message}` : ''}`;
});

const taken = async (source: Readable, size: number): Promise<Buffer> => {
    const chunk: unknown = source.read(size);
    if (Buffer.isBuffer(chunk)) return chunk;
    await once(source, 'readable');
    return taken(source, size);
};

async function* partitioned(source: Readable, sizes: readonly number[]): AsyncGenerator<Buffer> {
    for (const size of sizes) yield taken(source, size);
    yield* source;
}

// --- [TESTS] ---------------------------------------------------------------------------

await test('a delivery reaches its handler whole and settles once however its bytes arrive', async (context) => {
    const frames = [superseded, delivered, superseded];
    const bytes = Buffer.from(frames.join(''));
    const partitions = [
        { name: 'every frame in one chunk', sizes: [bytes.length] },
        { name: 'one frame in each chunk', sizes: frames.map((frame) => Buffer.byteLength(frame)) },
        { name: 'one byte in each chunk', sizes: Array.from(bytes, () => 1) },
        ...['𐍈', '\u2028', '\u2029', '\n'].flatMap((character) => {
            const start = bytes.indexOf(character, superseded.length);
            return Array.from({ length: Buffer.byteLength(character) + 1 }, (_, offset) => ({
                name: `a cut ${offset} bytes into U+${character.codePointAt(0)?.toString(16)}`,
                sizes: [start + offset, bytes.length - start - offset],
            }));
        }),
    ];
    await Promise.all(partitions.map(({ name, sizes }) => context.test(name, { timeout: 10_000 }, async (partition) => {
        const observed: Job[] = [];
        const { finished, next, rest, send } = await connected(partition, (job) => { observed.push(job); }, {
            transport: (source) => partitioned(source, sizes),
        });
        send({ text: bytes.toString() });
        const received = [await next(), await next()];
        send({ text: acknowledged, status: 0 });
        await finished;
        assert.deepEqual({ observed, received, rest: await rest() }, {
            observed: [{
                id: '9007199254740993',
                delivery: '01a2127a-5c3e-7c01-9d6f-2f1b3c4d5e6f',
                attempt: 2,
                enqueued: '2026-11-24T03:00:00.123456789Z',
                headers: { '𐍈': 'north\u2028south\u2029', note: 'first\r\nsecond' },
                payload: { title: 'one\u2028two\u2029three 𐍈', lines: ['a\r\nb', null, true, -0.5, { '\u2028': [] }] },
            }],
            received: [opening, { complete: { id: '9007199254740993', delivery: '01a2127a-5c3e-7c01-9d6f-2f1b3c4d5e6f', outcome: 'completed' } }],
            rest: [],
        });
    })));
});

await test('each attempt settles under its own delivery with the payload it carried', { timeout: 10_000 }, async (context) => {
    const refusal = new RangeError('no such upload');
    const report = context.mock.method(console, 'error', () => null);
    const observed: unknown[] = [];
    const stop = new AbortController();
    const { finished, next, rest, send } = await connected(context, ({ id, delivery, attempt, payload }) => {
        observed.push([id, delivery, attempt, payload]);
        if (delivery === 'first') throw refusal;
    }, { signal: stop.signal });
    const received = [await next(), ...await Array.fromAsync([
        '"id":"7","delivery":"first","attempt":1,"payload":null',
        '"id":"7","delivery":"second","attempt":2,"payload":null',
        '"id":"8","delivery":"third","attempt":1,"payload":"{\\"cancel\\":{}}"',
        '"id":"9","delivery":"fourth","attempt":1,"payload":["shutdown",{"work":{"id":"7"}},""]',
        '"id":"10","delivery":"fifth","attempt":1,"payload":false',
    ], (fields) => {
        send({ text: `{"work":{${fields},"enqueued":"2026-11-24T03:00:00Z","headers":{}}}\n` });
        return next();
    })];
    stop.abort();
    received.push(await next());
    send({ text: acknowledged, status: 0 });
    await finished;
    assert.deepEqual({ observed, received, rest: await rest(), reported: report.mock.calls.map((call) => call.arguments) }, {
        observed: [
            ['7', 'first', 1, null],
            ['7', 'second', 2, null],
            ['8', 'third', 1, '{"cancel":{}}'],
            ['9', 'fourth', 1, ['shutdown', { work: { id: '7' } }, '']],
            ['10', 'fifth', 1, false],
        ],
        received: [
            opening,
            { complete: { id: '7', delivery: 'first', outcome: { retry: { delay: null } } } },
            { complete: { id: '7', delivery: 'second', outcome: 'completed' } },
            { complete: { id: '8', delivery: 'third', outcome: 'completed' } },
            { complete: { id: '9', delivery: 'fourth', outcome: 'completed' } },
            { complete: { id: '10', delivery: 'fifth', outcome: 'completed' } },
            { shutdown: {} },
        ],
        rest: [],
        reported: [[refusal]],
    });
});

await test('a broken connection rejects and dispatches nothing it cut short', async (context) => {
    await Promise.all([
        { name: 'a malformed frame ahead of a whole one', text: `{"work":{"id":"7"\n${opened}`, failure: SyntaxError },
        { name: 'an exit inside a frame', text: opened.slice(0, opened.indexOf('headers')), status: 0, failure: /before acknowledging shutdown/u },
    ].map(({ name, failure, ...instruction }) => context.test(name, { timeout: 10_000 }, async (broken) => {
        const observed: Job[] = [];
        const { finished, next, rest, send } = await connected(broken, (job) => { observed.push(job); });
        const received = [await next()];
        send(instruction);
        await assert.rejects(finished, failure);
        assert.deepEqual({ observed, received, rest: await rest() }, { observed: [], received: [opening], rest: [] });
    })));
});

await test('work settles after the cleanup of the handler it cancelled', async (context) => {
    await Promise.all([
        {
            name: 'once its shutdown is acknowledged',
            text: `${superseded}${cancelled}${acknowledged}`,
            status: 0,
            want: ['aborted for timeout', 'peer closed', 'cleaned up', 'resolved'],
        },
        { name: 'once its engine is lost', status: 3, want: ['aborted for lost', 'peer closed', 'cleaned up', 'rejected for status 3'] },
    ].map(({ name, want, ...instruction }) => context.test(name, { timeout: 10_000 }, async (ending) => {
        const events: string[] = [];
        const entered = Promise.withResolvers<void>();
        const cleanup = Promise.withResolvers<void>();
        const { finished, closed, send } = await connected(ending, async (_job, signal) => {
            entered.resolve();
            await once(signal, 'abort');
            events.push(`aborted for ${signal.reason}`);
            await cleanup.promise;
            events.push('cleaned up');
        });
        const settled = outcome(finished).then((ended) => events.push(ended));
        send({ text: opened });
        await entered.promise;
        send(instruction);
        await closed;
        await setImmediate();
        events.push('peer closed');
        cleanup.resolve();
        await settled;
        assert.deepEqual(events, want);
    })));
});

await test('a completion its departed engine cannot take leaves the ending to that engine', async (context) => {
    await Promise.all([
        { name: 'after an acknowledged shutdown', text: acknowledged, status: 0, want: 'resolved' },
        { name: 'after a loss', text: '', status: 3, want: 'rejected for status 3 after write EPIPE' },
    ].map(({ name, text, status, want }) => context.test(name, { timeout: 10_000 }, async (departure) => {
        const entered = Promise.withResolvers<void>();
        const handled = Promise.withResolvers<void>();
        const refused = Promise.withResolvers<void>();
        const arrived = Promise.withResolvers<void>();
        const { child, finished, next, send } = await connected(departure, async () => {
            entered.resolve();
            await handled.promise;
        }, {
            transport: async function* (source) {
                yield taken(source, Buffer.byteLength(opened));
                await arrived.promise;
                yield* source;
            },
        });
        const settled = outcome(finished);
        assert.deepEqual(await next(), opening);
        send({ text: opened });
        await entered.promise;
        send({ text, hangup: true });
        assert.equal(await next(), 'hung up');
        child.stdin?.once('close', refused.resolve);
        handled.resolve();
        await refused.promise;
        arrived.resolve();
        send({ status });
        assert.equal(await settled, want);
    })));
});
