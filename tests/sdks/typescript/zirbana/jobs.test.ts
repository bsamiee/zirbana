import assert from 'node:assert/strict';
import { once } from 'node:events';
import { copyFile, mkdtempDisposable, readFile, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test, type TestContext } from 'node:test';
import { setImmediate } from 'node:timers/promises';
import { Engine } from 'zirbana/engine';
import { send, work, type Job } from 'zirbana/jobs';
import contract from '../../jobs.json' with { type: 'json' };

// --- [FIXTURES] ------------------------------------------------------------------------

interface Exchange {
    readonly turns: readonly { readonly engine: readonly unknown[]; readonly raw?: string | undefined; readonly worker: readonly unknown[] }[];
    readonly deaf?: boolean | undefined;
    readonly status?: number | null | undefined;
}

interface Row extends Exchange {
    readonly name: string;
    readonly reasons?: readonly string[] | undefined;
    readonly fails?: boolean | undefined;
}

type Handler = (job: Job, signal: AbortSignal, app: { readonly stop: AbortController; readonly closed: Promise<unknown> }) => Promise<void>;

const { opening: { source: { pool_url: poolUrl, ...source }, slots, worker: options }, outcomes } = contract;
const queue = { ...source, poolUrl, store: 'postgres', role: 'receiver' } as const;

const exchanged = async (context: TestContext, exchange: Exchange, handler: Handler) => {
    const { path, remove } = await mkdtempDisposable(join(tmpdir(), 'jobs-'));
    context.after(remove);
    await Promise.all([copyFile(new URL('../../engine.js', import.meta.url), join(path, 'internal')), writeFile(join(path, 'work'), JSON.stringify(exchange))]);
    const engine = new Engine({ directory: path, executable: process.execPath });
    const start = context.mock.method(engine, 'start');
    const stop = new AbortController();
    const { promise: closed, resolve } = Promise.withResolvers<unknown>();
    const working = work(queue, (job, signal) => handler(job, signal, { stop, closed }), { ...options, slots, engine, signal: stop.signal });
    start.mock.calls[0]?.result?.once('close', resolve);
    const failure = await working.then(() => undefined, (error: unknown) => error);
    const lines = (await readFile(join(path, 'answers'), 'utf8')).trimEnd().split('\n');
    return { failure, answers: lines.map((line): unknown => JSON.parse(line)) };
};

const delivered = (payload: string, attempt = 1, headers = '{}') =>
    Buffer.from(`{"work":{"id":"a","delivery":"a${attempt}","attempt":${attempt},"enqueued":"2026-12-24T08:00:01Z","headers":${headers},"payload":${payload}}}\n`);

const settled = (answer: unknown) => {
    if (typeof answer === 'string') return answer;
    const { outcome, ...lease } = answer as { readonly outcome: keyof typeof outcomes };
    return { complete: { ...lease, outcome: outcomes[outcome] } };
};

const rows: readonly Row[] = [...contract.served, ...contract.faulted];

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CONTRACT]

await Promise.all(rows.map(({ name, reasons = [], fails = false, ...exchange }) => test(name, { timeout: 10_000 }, async (context) => {
    const report = context.mock.method(console, 'error', () => null);
    const observed: unknown[] = [];
    const raised: unknown[][] = [];
    const { failure, answers } = await exchanged(context, exchange, async ({ attempt, payload }, signal, { stop }) => {
        const words = (payload as readonly (readonly string[])[])[attempt - 1] ?? [];
        if (words.includes('stop')) stop.abort();
        if (words.includes('fail')) {
            const refusal = new RangeError(contract.failure);
            raised.push([refusal]);
            throw refusal;
        }
        if (!words.includes('hold') && !words.includes('absorb')) return;
        if (!signal.aborted) await once(signal, 'abort');
        observed.push(signal.reason);
        if (words.includes('hold')) signal.throwIfAborted();
    });
    const expected = exchange.turns.map(({ worker }) => worker.map((answer) => settled(answer))).filter((worker) => worker.length > 0);
    assert.deepEqual(answers.map((turn) => new Set(turn as unknown[])), [[contract.opening], ...expected].map((turn) => new Set<unknown>(turn)));
    assert.deepEqual({ observed, fails: failure instanceof Error }, { observed: reasons, fails }, String(failure));
    assert.deepEqual(report.mock.calls.map((call) => call.arguments), raised);
})));

await test('work settles after the cleanup of a handler whose engine has gone', { timeout: 10_000 }, async (context) => {
    let cleaned = false;
    const exchange = { turns: [{ engine: [], raw: delivered('null').toString('latin1'), worker: [] }], status: 3 };
    const { failure } = await exchanged(context, exchange, async (_job, signal, { closed }) => {
        await once(signal, 'abort');
        await closed;
        await setImmediate();
        cleaned = true;
    });
    assert.match(String(failure), /status 3/u);
    assert.ok(cleaned);
});

// --- [PAYLOADS]

await test('a number reaches the handler exactly, and one that cannot be sent exactly is refused before the transaction', { timeout: 10_000 }, async (context) => {
    const huge = 10n ** 310n;
    const payload = `[9007199254740993,{"ids":[9007199254740992,-9007199254740992,-9007199254740993,${huge},-${huge}],"quoted":"9007199254740993"},9007199254740991,-9007199254740991,-0,0.25,1e20,9007199254740992.0]`;
    const observed: unknown[] = [];
    await exchanged(context, { turns: [{ engine: [], raw: delivered(payload).toString('latin1'), worker: [null] }, { engine: ['shutdown'], worker: [] }] }, (job) => {
        observed.push(job.payload);
        return Promise.resolve();
    });
    assert.deepEqual(observed, [[
        9_007_199_254_740_993n,
        { ids: [9_007_199_254_740_992n, -9_007_199_254_740_992n, -9_007_199_254_740_993n, huge, -huge], quoted: '9007199254740993' },
        Number.MAX_SAFE_INTEGER, Number.MIN_SAFE_INTEGER, -0, 0.25, 1e20, 2 ** 53,
    ]]);
    const transaction = context.mock.fn();
    await Promise.all([2 ** 53, { ids: [1, -(2 ** 53)] }, Number.NaN, { total: Number.NEGATIVE_INFINITY }].map((unsafe) =>
        assert.rejects(send(transaction as unknown as Parameters<typeof send>[0], { ...queue, role: 'sender' }, unsafe), RangeError)));
    assert.equal(transaction.mock.callCount(), 0);
});

await test('a delivery reaches its handler whole wherever reads cut its line', { timeout: 10_000 }, async (context) => {
    const payload = '{"title":"one\u2028two\u2029three 𐍈","lines":["a\\r\\nb",null,true,{"\u2028":[]}]}';
    const line = (attempt: number, padding = '') => delivered(padding + payload, attempt, '{"𐍈":"north\u2028south\u2029"}');
    const cuts = Array.from(line(1000), (_, cut) => ({ cut, bytes: line(1000 + cut) }));
    const lines = [...cuts, { cut: 0, bytes: line(1000 + cuts.length, ' '.repeat(2 ** 18)) }];
    const observed: unknown[] = [];
    const turns = lines.map(({ cut, bytes }, index) => {
        const next = lines[index + 1];
        const raw = Buffer.concat([bytes.subarray(cut), ...(next === undefined ? [] : [next.bytes.subarray(0, next.cut)])]);
        return { engine: [], raw: raw.toString('latin1'), worker: [null] };
    });
    const { failure } = await exchanged(context, { turns: [...turns, { engine: ['shutdown'], worker: [] }] }, ({ attempt, headers, payload: received }) => {
        observed.push({ attempt, headers, received });
        return Promise.resolve();
    });
    assert.ifError(failure);
    assert.deepEqual(observed, lines.map((_, index) => ({
        attempt: 1000 + index,
        headers: { '𐍈': 'north\u2028south\u2029' },
        received: { title: 'one\u2028two\u2029three 𐍈', lines: ['a\r\nb', null, true, { '\u2028': [] }] },
    })));
});
