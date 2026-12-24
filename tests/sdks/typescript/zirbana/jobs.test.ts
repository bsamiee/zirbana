import assert from 'node:assert/strict';
import { once } from 'node:events';
import { mkdtempDisposable, readFile, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test, type TestContext } from 'node:test';
import { setImmediate } from 'node:timers/promises';
import { Engine } from 'zirbana/engine';
import { work, type Job } from 'zirbana/jobs';

// --- [FIXTURES] ------------------------------------------------------------------------

const peer = `
import { appendFileSync, closeSync, readFileSync, writeFileSync } from 'node:fs';
import { createInterface } from 'node:readline';

const replies = JSON.parse(readFileSync(process.argv[2], 'utf8'));
const reply = () => {
    const { output = '', hangup, status } = replies.shift();
    if (hangup) closeSync(0);
    writeFileSync(1, Buffer.from(output));
    if (status !== undefined) process.exit(status);
};
process.on('SIGTERM', reply);
for await (const line of createInterface({ input: process.stdin })) {
    appendFileSync('requests', line + '\\n');
    reply();
}
`;

interface Reply {
    readonly output?: string | Buffer;
    readonly hangup?: true;
    readonly status?: number;
}

const queue = { store: 'postgres', name: 'uploads', url: 'postgres://media@db/media', poolUrl: 'postgres://media@pool/media', role: 'receiver' } as const;
const opening = { source: { queue: { store: 'postgres', name: 'uploads', url: 'postgres://media@db/media', pool_url: 'postgres://media@pool/media' } } };
const lease = { id: '01a2a627-4d94-7283-95b4-592502eb3324', delivery: '01a2127a-5c3e-7c01-9d6f-2f1b3c4d5e6f', attempt: 2 };
const enqueued = '2026-11-24T03:00:00.123456789Z';
const delivered = (payload: string, { id, delivery, attempt } = lease, headers = '{}') =>
    `{"work":{"id":"${id}","delivery":"${delivery}","attempt":${attempt},"enqueued":"${enqueued}","headers":${headers},"payload":${payload}}}\n`;
const cancelled = (reason: string, delivery = lease.delivery) => `${JSON.stringify({ cancel: { ...lease, delivery, reason } })}\n`;
const acknowledged = '"shutdown"\n';
const settlement = (outcome: unknown, { id, delivery } = lease) => ({ complete: { id, delivery, outcome } });
const retry = { retry: { delay: null } };

const receiving = async (context: TestContext, replies: readonly Reply[], handler: Parameters<typeof work>[1]) => {
    const { path, remove } = await mkdtempDisposable(join(tmpdir(), 'jobs-'));
    context.after(remove);
    await Promise.all([writeFile(join(path, 'internal'), peer), writeFile(join(path, 'work'), JSON.stringify(replies))]);
    const engine = new Engine({ directory: path, executable: process.execPath });
    const start = context.mock.method(engine, 'start');
    const stop = new AbortController();
    const finished = work(queue, handler, { engine, signal: stop.signal });
    const child = start.mock.calls[0]?.result;
    assert.ok(child);
    context.after(() => child.kill('SIGKILL'));
    const requests = async () => (await readFile(join(path, 'requests'), 'utf8')).trimEnd().split('\n').map((line): unknown => JSON.parse(line));
    return { child, finished, requests, stop };
};

const settled = (finished: Promise<void>) => finished.then(() => ({ message: 'resolved', cause: undefined }), (error: unknown) => {
    assert.ok(error instanceof Error);
    return error;
});

// --- [TESTS] ---------------------------------------------------------------------------

await test('integers past the safe range reach the handler exactly and other numbers stay numbers', { timeout: 10_000 }, async (context) => {
    const huge = 10n ** 310n;
    const observed: unknown[] = [];
    const { finished } = await receiving(context, [
        { output: delivered('9007199254740993') },
        { output: delivered(`{"ids":[9007199254740992,-9007199254740992,-9007199254740993,${huge},-${huge}],"quoted":"9007199254740993"}`) },
        { output: delivered('[9007199254740991,-9007199254740991,-0,0.25,1e20,9007199254740992.0]') },
        { output: acknowledged },
    ], ({ payload }) => { observed.push(payload); });
    await finished;
    assert.deepEqual(observed, [
        9_007_199_254_740_993n,
        { ids: [9_007_199_254_740_992n, -9_007_199_254_740_992n, -9_007_199_254_740_993n, huge, -huge], quoted: '9007199254740993' },
        [Number.MAX_SAFE_INTEGER, Number.MIN_SAFE_INTEGER, -0, 0.25, 1e20, 2 ** 53],
    ]);
});

await test('a delivery reaches its handler whole wherever reads cut its frame', { timeout: 10_000 }, async (context) => {
    const payload = '{"title":"one\u2028two\u2029three 𐍈","lines":["a\\r\\nb",null,true,{"\u2028":[]}]}';
    const frame = (attempt: number, padding = '') => Buffer.from(delivered(padding + payload, { ...lease, attempt }, '{"𐍈":"north\u2028south\u2029"}'));
    const cuts = Array.from(frame(1_000), (_, cut) => ({ cut, bytes: frame(1_000 + cut) }));
    const frames = [...cuts, { cut: 0, bytes: frame(1_000 + cuts.length, ' '.repeat(2 ** 18)) }];
    const observed: Job[] = [];
    const { finished } = await receiving(context, [
        ...frames.map(({ cut, bytes }, index) => {
            const next = frames[index + 1];
            return { output: Buffer.concat([bytes.subarray(cut), ...(next === undefined ? [] : [next.bytes.subarray(0, next.cut)])]) };
        }),
        { output: acknowledged },
    ], (job) => { observed.push(job); });
    await finished;
    assert.deepEqual(observed, frames.map((_, index) => ({
        id: lease.id,
        delivery: lease.delivery,
        attempt: 1_000 + index,
        enqueued,
        headers: { '𐍈': 'north\u2028south\u2029' },
        payload: { title: 'one\u2028two\u2029three 𐍈', lines: ['a\r\nb', null, true, { '\u2028': [] }] },
    })));
});

await test('a failed attempt, its retry and the next job each settle under their own identity', { timeout: 10_000 }, async (context) => {
    const refusal = new RangeError('no such upload');
    const report = context.mock.method(console, 'error', () => null);
    const [failed, retried, next] = [
        { id: '7', delivery: 'first', attempt: 1 },
        { id: '7', delivery: 'second', attempt: 2 },
        { id: '8', delivery: 'third', attempt: 1 },
    ] as const;
    const { finished, requests } = await receiving(context, [
        ...[failed, retried, next].map((attempt) => ({ output: delivered('null', attempt) })),
        { output: acknowledged },
    ], ({ delivery }) => { if (delivery === failed.delivery) throw refusal; });
    await finished;
    assert.deepEqual(await requests(), [opening, settlement(retry, failed), settlement('completed', retried), settlement('completed', next)]);
    assert.deepEqual(report.mock.calls.map((call) => call.arguments), [[refusal]]);
});

await test('a broken connection rejects and dispatches nothing it cut short', async (context) => {
    await Promise.all([
        { name: 'a malformed frame ahead of a whole one', reply: { output: `{"work":{"id":"7"\n${delivered('null')}` }, failure: SyntaxError },
        { name: 'an exit before the end of a frame', reply: { output: delivered('null').trimEnd(), status: 0 }, failure: /status 0 before/u },
    ].map(({ name, reply, failure }) => context.test(name, { timeout: 10_000 }, async (row) => {
        const observed: Job[] = [];
        const { finished, requests } = await receiving(row, [reply], (job) => { observed.push(job); });
        await assert.rejects(finished, failure);
        assert.deepEqual({ observed, requests: await requests() }, { observed: [], requests: [opening] });
    })));
});

await test('only the live delivery can cancel a handler and a cancelled attempt requests retry', { timeout: 10_000 }, async (context) => {
    const reasons: unknown[] = [];
    const { finished, requests, stop } = await receiving(context, [
        { output: delivered('null') },
        { output: cancelled('lost', '01a2127a-1111-7c01-9d6f-2f1b3c4d5e6f') + cancelled('timeout') },
        { output: acknowledged },
    ], async (_job, signal) => {
        stop.abort();
        await once(signal, 'abort');
        reasons.push(signal.reason);
    });
    await finished;
    assert.deepEqual(await requests(), [opening, { shutdown: {} }, settlement(retry)]);
    assert.deepEqual(reasons, ['timeout']);
});

await test('work settles after a cancelled handler finishes cleanup, even once the engine has exited', async (context) => {
    await Promise.all([
        { name: 'timeout', reply: { output: cancelled('timeout') + acknowledged, status: 0 }, outcome: /^resolved$/u },
        { name: 'shutdown', reply: { output: acknowledged, status: 0 }, outcome: /^resolved$/u },
        { name: 'lost', reply: { status: 3 }, outcome: /status 3 before/u },
    ].map(({ name, reply, outcome }) => context.test(name, { timeout: 10_000 }, async (row) => {
        const cleaned: unknown[] = [];
        const { child, finished, stop } = await receiving(row, [{ output: delivered('null') }, reply], async (_job, signal) => {
            stop.abort();
            await once(signal, 'abort');
            await exited;
            cleaned.push(signal.reason);
        });
        const exited = once(child, 'close').then(() => setImmediate());
        assert.match((await settled(finished)).message, outcome);
        assert.deepEqual(cleaned, [name]);
    })));
});

await test('a refused completion leaves the outcome to the acknowledgement and exit status', async (context) => {
    await Promise.all([
        { name: 'acknowledged success', reply: { output: acknowledged, status: 0 }, outcome: /^resolved$/u },
        { name: 'acknowledged failure', reply: { output: acknowledged, status: 3 }, outcome: /status 3$/u },
        { name: 'unacknowledged success', reply: { status: 0 }, outcome: /status 0 before/u },
    ].map(({ name, reply, outcome }) => context.test(name, { timeout: 10_000 }, async (row) => {
        const { child, finished } = await receiving(row, [{ hangup: true, output: delivered('null') }, reply], () => Promise.resolve());
        assert.ok(child.stdin);
        const result = settled(finished);
        const refusal: unknown = (await once(child.stdin, 'error'))[0];
        child.kill('SIGTERM');
        const { message, cause } = await result;
        assert.match(message, outcome);
        assert.equal(cause, message === 'resolved' ? undefined : refusal);
    })));
});
