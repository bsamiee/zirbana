import assert from 'node:assert/strict';
import { once } from 'node:events';
import { mkdtempDisposable, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test, type TestContext } from 'node:test';
import { setImmediate } from 'node:timers/promises';
import { Engine } from 'zirbana/engine';
import { send, work, type Job } from 'zirbana/jobs';
import contract from '../../jobs.json' with { type: 'json' };

// --- [FIXTURES] ------------------------------------------------------------------------

interface Row {
    readonly name: string;
    readonly reasons?: readonly string[] | undefined;
    readonly fails?: string | undefined;
}

type Handler = (job: Job, signal: AbortSignal, app: { readonly stop: AbortController; readonly closed: Promise<unknown> }) => Promise<void>;

const { source: { pool_url: poolUrl, ...source }, slots, worker: options } = contract.opening;
const queue = { ...source, poolUrl, store: 'postgres', role: 'receiver' } as const;
const rows: readonly Row[] = [...contract.served, ...contract.faulted];

const exchanged = async (context: TestContext, exchange: object, handler: Handler): Promise<unknown> => {
    const { path, remove } = await mkdtempDisposable(join(tmpdir(), 'jobs-'));
    context.after(remove);
    await writeFile(join(path, 'exchange.json'), JSON.stringify(exchange));
    const engine = new Engine({ directory: path, executable: join(import.meta.dirname, '../../engine.js') });
    const start = context.mock.method(engine, 'start');
    const stop = new AbortController();
    const { promise: closed, resolve } = Promise.withResolvers<unknown>();
    const working = work(queue, (job, signal) => handler(job, signal, { stop, closed }), { ...options, slots, engine, signal: stop.signal });
    start.mock.calls[0]?.result?.once('close', resolve);
    return working.then(() => undefined, (error: unknown) => error);
};

const delivered = (attempt: number, payload: string, headers = '{}') =>
    Buffer.from(`{"work":{"id":"a","delivery":"a${attempt}","attempt":${attempt},"enqueued":"2026-12-24T08:00:01Z","headers":${headers},"payload":${payload}}}\n`);

const received = async (context: TestContext, chunks: readonly Buffer[]) => {
    const jobs: Pick<Job, 'attempt' | 'headers' | 'payload'>[] = [];
    const turns = chunks.map((chunk, index) => ({ raw: chunk.toString('latin1'), worker: [{ complete: { of: `a${1000 + index}`, outcome: 'completed' } }] }));
    assert.ifError(await exchanged(context, { turns: [...turns, { engine: ['shutdown'] }] }, ({ attempt, headers, payload }) => {
        jobs.push({ attempt, headers, payload });
        return Promise.resolve();
    }));
    return jobs;
};

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CONTRACT]

await Promise.all(rows.map(({ name, reasons = [], fails = '^undefined$', ...exchange }) => test(name, { timeout: 10_000 }, async (context) => {
    const report = context.mock.method(console, 'error', () => null);
    const observed: unknown[] = [];
    const raised: unknown[][] = [];
    const failure = await exchanged(context, exchange, async ({ attempt, payload }, signal, { stop, closed }) => {
        const words = new Set((payload as readonly (readonly string[])[])[attempt - 1]);
        if (words.has('stop')) stop.abort();
        if (words.has('fail')) {
            const refusal = new RangeError(contract.failure);
            raised.push([refusal]);
            throw refusal;
        }
        if (words.isDisjointFrom(new Set(['hold', 'absorb', 'linger']))) return;
        if (!signal.aborted) await once(signal, 'abort');
        if (words.has('linger')) await closed.then(() => setImmediate());
        observed.push(signal.reason);
        if (!words.has('absorb')) signal.throwIfAborted();
    });
    assert.match(String(failure), new RegExp(fails, 'u'));
    assert.deepEqual({ observed, reported: report.mock.calls.map((call) => call.arguments) }, { observed: reasons, reported: raised });
})));

// --- [PAYLOADS]

await test('a number reaches the handler exactly, and one that cannot be sent exactly is refused before the transaction', { timeout: 10_000 }, async (context) => {
    const huge = 10n ** 310n;
    const ids = `[9007199254740992,-9007199254740992,-9007199254740993,${huge},-${huge}]`;
    const numbers = '9007199254740991,-9007199254740991,-0,0.25,1e20,9007199254740992.0';
    const [job] = await received(context, [delivered(1000, `[9007199254740993,{"ids":${ids},"quoted":"9007199254740993"},${numbers}]`)]);
    assert.deepEqual(job?.payload, [
        9_007_199_254_740_993n,
        { ids: [9_007_199_254_740_992n, -9_007_199_254_740_992n, -9_007_199_254_740_993n, huge, -huge], quoted: '9007199254740993' },
        Number.MAX_SAFE_INTEGER, Number.MIN_SAFE_INTEGER, -0, 0.25, 1e20, 2 ** 53,
    ]);
    const transaction = context.mock.fn();
    await Promise.all([2 ** 53, { ids: [1, -(2 ** 53)] }, Number.NaN, { total: Number.NEGATIVE_INFINITY }].map((unsafe) =>
        assert.rejects(send(transaction as unknown as Parameters<typeof send>[0], { ...queue, role: 'sender' }, unsafe), RangeError)));
    assert.equal(transaction.mock.callCount(), 0);
});

await test('a delivery reaches its handler whole wherever reads cut its line', { timeout: 10_000 }, async (context) => {
    const sent = '{"title":"one\u2028two\u2029three 𐍈","lines":["a\\r\\nb",null,true,{"\u2028":[]}]}';
    const line = (attempt: number, padding = '') => delivered(attempt, padding + sent, '{"𐍈":"north\u2028south\u2029"}');
    const lines = Array.from(line(1000), (_, cut) => ({ cut, bytes: line(1000 + cut) }));
    const all = [...lines, { cut: 0, bytes: line(1000 + lines.length, ' '.repeat(2 ** 18)) }];
    const chunks = all.map(({ cut, bytes }, index) => Buffer.concat([bytes.subarray(cut), all[index + 1]?.bytes.subarray(0, all[index + 1]?.cut) ?? Buffer.of()]));
    assert.deepEqual(await received(context, chunks), all.map((_, index) => ({
        attempt: 1000 + index,
        headers: { '𐍈': 'north\u2028south\u2029' },
        payload: { title: 'one\u2028two\u2029three 𐍈', lines: ['a\r\nb', null, true, { '\u2028': [] }] },
    })));
});
