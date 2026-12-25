import assert from 'node:assert/strict';
import { AsyncLocalStorage } from 'node:async_hooks';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { copyFile, mkdtempDisposable, readFile, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createInterface } from 'node:readline';
import { test, type TestContext } from 'node:test';
import { setImmediate } from 'node:timers/promises';
import { inspect } from 'node:util';
import { context as contexts, createContextKey, propagation, ROOT_CONTEXT, type Context } from '@opentelemetry/api';
import { Engine } from 'zirbana/engine';
import { send, signal, subscribe, work, type Handler, type Job, type Outcome, type SubscribeOptions } from 'zirbana/jobs';
import { protocol } from '../../../../sdks/typescript/zirbana/protocol.ts';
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
    readonly effects?: readonly string[] | undefined;
    readonly results?: readonly unknown[] | undefined;
    readonly fails?: boolean | undefined;
}

type Word =
    | 'stop' | 'fail' | 'hold' | 'absorb'
    | { readonly step: string; readonly returns?: unknown; readonly fails?: boolean }
    | { readonly sleep: string }
    | { readonly wait: string; readonly timeout: string }
    | { readonly answers: 'postponed' | 'rejected' | 'explained' };

interface App {
    readonly stop: AbortController;
    readonly closed: Promise<unknown>;
}

const { opening: { source: { pool_url: poolUrl, ...source }, slots, worker: options } } = contract;
const outcomes = { ...contract.outcomes, failed: { retry: { delay: null, reason: contract.failure } } } as const;
const queue = { ...source, poolUrl, store: 'postgres', role: 'receiver' } as const;
const quiet = { engine: ['shutdown'], worker: [] };

const parsed = (line: string): unknown => JSON.parse(line, (_key, value: unknown, { source: text = '' }) =>
    (typeof value === 'number' && !Number.isSafeInteger(value) ? BigInt(text) : value));

const scripted = async (context: TestContext, exchange: Exchange) => {
    const { path, remove } = await mkdtempDisposable(join(tmpdir(), 'jobs-'));
    context.after(remove);
    await Promise.all([copyFile(new URL('../../engine.js', import.meta.url), join(path, 'internal')), writeFile(join(path, 'work'), JSON.stringify(exchange))]);
    const answers = async () => (await readFile(join(path, 'answers'), 'utf8')).trimEnd().split('\n').map((line) => parsed(line)) as (readonly unknown[])[];
    return { path, answers };
};

const exchanged = async (context: TestContext, exchange: Exchange, handler: (job: Job, signal: AbortSignal, app: App) => ReturnType<Handler>) => {
    const { path, answers } = await scripted(context, exchange);
    const engine = new Engine({ directory: path, executable: process.execPath });
    const start = context.mock.method(engine, 'start');
    const stop = new AbortController();
    const { promise: closed, resolve } = Promise.withResolvers<unknown>();
    const working = work(queue, (job, over) => handler(job, over, { stop, closed }), { ...options, slots, engine, signal: stop.signal });
    start.mock.calls[0]?.result?.once('close', resolve);
    const failure = await working.then(() => null, (error: unknown) => error);
    return { failure, answers: await answers() };
};

const delivered = (payload: string, attempt = 1, headers = '{}') =>
    Buffer.from(`{"work":{"id":"a","delivery":"a${attempt}","attempt":${attempt},"enqueued":"2026-12-24T08:00:01Z","headers":${headers},"payload":${payload}}}\n`);

const settled = (answer: unknown) => {
    if (typeof answer !== 'object' || answer === null || !('outcome' in answer)) return answer;
    const { outcome, ...lease } = answer as { readonly outcome: keyof typeof outcomes };
    return { complete: { ...lease, outcome: outcomes[outcome] } };
};

const asked = (kind: 'step' | 'sleep' | 'wait' | 'recorded', line: object) => ({ [kind]: { delivery: 'a1', ...line } });

const played = (...turns: Exchange['turns']): Exchange => {
    const [first, ...rest] = turns;
    return { turns: [{ engine: [], raw: delivered('null').toString('latin1'), worker: first?.worker ?? [] }, ...rest, quiet] };
};

const rows: readonly Row[] = [...contract.served, ...contract.faulted, ...contract.asked];

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CONTRACT]

await Promise.all(rows.map(({ name, reasons = [], effects = [], results = [], fails = false, ...exchange }) => test(name, { timeout: 10_000 }, async (context) => {
    const report = context.mock.method(console, 'error', () => null);
    const observed: { readonly reasons: unknown[]; readonly effects: string[]; readonly results: unknown[]; readonly raised: unknown[] } = { reasons: [], effects: [], results: [], raised: [] };
    const fail = (): never => {
        observed.raised.push(new RangeError(contract.failure));
        throw observed.raised.at(-1);
    };
    const follow = async (word: Word, job: Job, over: AbortSignal, stop: AbortController): Promise<Outcome | undefined> => {
        if (word === 'stop') stop.abort();
        else if (word === 'fail') fail();
        else if (typeof word === 'string') {
            if (!over.aborted) await once(over, 'abort');
            observed.reasons.push(over.reason);
            if (word === 'hold') over.throwIfAborted();
        } else if ('step' in word) {
            observed.results.push(await job.step(word.step, () => {
                observed.effects.push(word.step);
                return word.fails === true ? fail() : word.returns;
            }).finally(() => { if (over.aborted) observed.reasons.push(over.reason); }));
        } else if ('sleep' in word) await job.sleep(word.sleep);
        else if ('wait' in word) observed.results.push(await job.wait(word.wait, { timeout: word.timeout }));
        else return outcomes[word.answers];
        return undefined;
    };
    const { failure, answers } = await exchanged(context, exchange, async (job, over, { stop }) => {
        const words = (job.payload as readonly (readonly Word[])[])[job.attempt - 1] ?? [];
        return words.reduce<Promise<Outcome | undefined>>(async (earlier, word) => await earlier ?? follow(word, job, over, stop), Promise.resolve(undefined));
    });
    const expected = exchange.turns.map(({ worker }) => worker.map((answer) => settled(answer))).filter((worker) => worker.length > 0);
    assert.deepEqual(answers.map((turn) => new Set(turn)), [[{ protocol, ...contract.opening }], ...expected].map((turn) => new Set<unknown>(turn)));
    const reported = report.mock.calls.flatMap((call) => call.arguments).filter((part) => Error.isError(part));
    assert.deepEqual({ ...observed, raised: reported, fails: failure instanceof Error }, { reasons, effects, results, raised: observed.raised, fails }, String(failure));
})));

// --- [ENDS]

await test('work settles after the cleanup of a handler whose engine has gone', { timeout: 10_000 }, async (context) => {
    let cleaned = false;
    const exchange = { turns: [{ engine: [], raw: delivered('null').toString('latin1'), worker: [] }], status: 3 };
    const { failure } = await exchanged(context, exchange, async (_job, over, { closed }) => {
        await once(over, 'abort');
        await closed;
        await setImmediate();
        cleaned = true;
    });
    assert.match(String(failure), /status 3/u);
    assert.ok(cleaned);
});

await test('a worker names the line that ended it, and a queue whose engine cannot start', { timeout: 10_000 }, async (context) => {
    const { failure } = await exchanged(context, { turns: [{ engine: [{ greeting: 'hello' }], worker: [] }], status: null }, () => 'failed');
    assert.match(String(failure), /worker of uploads stopped: The engine wrote \{ greeting: 'hello' \}/u);
    const unstarted = work(queue, () => 'failed', { engine: new Engine({ executable: '/absent' }), signal: new AbortController().signal });
    await assert.rejects(unstarted, (error: unknown) => /worker of uploads could not start[^]*spawn \/absent ENOENT/u.test(inspect(error)));
});

await test('SIGTERM drains a worker, and a second one ends its program', { timeout: 20_000 }, async (context) => {
    const program = `
        import { once } from 'node:events';
        import { setTimeout } from 'node:timers/promises';
        import { Engine } from 'zirbana/engine';
        import { work } from 'zirbana/jobs';
        const [directory, rest] = process.argv.slice(1);
        await work(${JSON.stringify(queue)}, async () => {
            console.log('running');
            await once(process, 'SIGTERM');
            console.log('draining');
            await setTimeout(Number(rest));
        }, { engine: new Engine({ directory, executable: process.execPath }) });
        console.log(process.listenerCount('SIGTERM') + process.listenerCount('SIGINT'));
    `;
    await Promise.all([
        { name: 'drained', rest: 0, output: ['running', 'draining', '0'], ended: [0, null] },
        { name: 'ended', rest: 60_000, output: ['running', 'draining'], ended: [null, 'SIGTERM'] },
    ].map(({ name, rest, output, ended }) => context.test(name, async (row) => {
        const { turns } = played({ engine: [], worker: ['shutdown', null] });
        const { path } = await scripted(row, { turns: turns.slice(0, rest > 0 ? 1 : 2) });
        const child = spawn(process.execPath, ['--input-type=module', '--eval', program, path, String(rest)], { cwd: import.meta.dirname, stdio: ['ignore', 'pipe', 'inherit'] });
        const closed = once(child, 'close');
        const printed: string[] = [];
        for await (const line of createInterface({ input: child.stdout })) {
            printed.push(line);
            if (line === 'running' || (line === 'draining' && rest > 0)) child.kill('SIGTERM');
        }
        assert.deepEqual({ printed, ended: await closed }, { printed: output, ended });
    })));
});

// --- [WORKFLOWS]

await test('steps asked for at once run one after another, and a job ends after the one its handler left', { timeout: 10_000 }, async (context) => {
    const order: string[] = [];
    const paid = new Date(0);
    const { answers } = await exchanged(context, played(
        { engine: [], worker: [null] },
        { engine: [asked('recorded', {})], worker: [null] },
        { engine: [asked('recorded', { result: null })], worker: [null] },
        { engine: [asked('recorded', {})], worker: [null] },
        { engine: [asked('recorded', { result: null })], worker: [null] },
    ), ({ step }) => {
        const effect = (name: string, result: unknown) => async () => {
            order.push(`${name} starts`);
            await setImmediate();
            order.push(`${name} ends`);
            return result;
        };
        void Promise.all([step('mail', effect('mail', undefined)), step('charge', effect('charge', { id: 9_007_199_254_740_993n, paid }))]);
    });
    assert.deepEqual(order, ['mail starts', 'mail ends', 'charge starts', 'charge ends']);
    assert.deepEqual(answers.slice(1).flat(), [
        asked('step', { name: 'mail' }),
        asked('step', { name: 'mail', result: null }),
        asked('step', { name: 'charge' }),
        asked('step', { name: 'charge', result: { id: 9_007_199_254_740_993n, paid: paid.toISOString() } }),
        { complete: { id: 'a', delivery: 'a1', outcome: 'completed' } },
    ]);
});

await test('a handler that catches a failed step can fail the job but neither pass the step nor complete', async (context) => {
    await Promise.all([
        { name: 'passes', next: ({ step }: Job) => step('mail', () => null).then(() => 'failed' as const), outcome: outcomes.failed },
        { name: 'completes', next: () => Promise.resolve(), outcome: outcomes.failed },
        { name: 'answers something of its own', next: () => Promise.resolve({ status: 200 } as never), outcome: outcomes.failed },
        { name: 'fails', next: () => Promise.resolve('failed' as const), outcome: outcomes.rejected },
    ].map(({ name, next, outcome }) => context.test(name, { timeout: 10_000 }, async (row) => {
        row.mock.method(console, 'error', () => null);
        const { answers } = await exchanged(row, played({ engine: [], worker: [null] }, { engine: [asked('recorded', {})], worker: [null] }), async (job) => {
            await job.step('charge', () => { throw new RangeError(contract.failure); }).catch(() => null);
            return next(job);
        });
        assert.deepEqual(answers.at(-1), [{ complete: { id: 'a', delivery: 'a1', outcome } }]);
    })));
});

await test('an effect that asks for another step is refused in place of waiting for itself', { timeout: 10_000 }, async (context) => {
    context.mock.method(console, 'error', () => null);
    const { answers } = await exchanged(context, played({ engine: [], worker: [null] }, { engine: [asked('recorded', {})], worker: [null] }), async ({ step }) => {
        await step('mail', () => step('nested', () => null));
    });
    assert.match(inspect(answers.at(-1), { depth: null }), /effect of step mail asks for step nested/u);
});

await test('a suspended handler reaches no catch, and its signal tells it to let go', { timeout: 10_000 }, async (context) => {
    const reached: unknown[] = [];
    await exchanged(context, played({ engine: [], worker: [null] }, { engine: [asked('recorded', {})], worker: [] }), async (job, over) => {
        over.addEventListener('abort', () => { reached.push(over.reason); });
        await job.sleep('1h').catch(() => 'caught').then((woke) => { reached.push(woke); });
    });
    assert.deepEqual(reached, ['suspended']);
});

// --- [STREAMS]

await test('a consumer of a stream reads with the group of its app, and a record prints without its headers and payload', { timeout: 10_000 }, async (context) => {
    const { role: _, store: __, ...stream } = { ...queue, app: 'media' };
    const record = { id: 'a', delivery: 'a1', attempt: 1, enqueued: '2026-12-24T08:00:01Z', position: 12, headers: { token: 'x' }, payload: { card: '4242' } };
    await Promise.all(([[12, { at: 12 }], ['end', 'end'], [undefined, undefined]] as const).map(([from, sent]) => context.test(String(from), async (row) => {
        const { path, answers } = await scripted(row, { turns: [{ engine: [{ work: record }], worker: [null] }, quiet] });
        const printed: string[] = [];
        const given: SubscribeOptions = { engine: new Engine({ directory: path, executable: process.execPath }), signal: new AbortController().signal, from, grace: '20s' };
        await subscribe(stream, 'thumbnails', (job) => { printed.push(inspect(job), JSON.stringify(job)); }, given);
        const entry = { id: 'a', delivery: 'a1', attempt: 1, enqueued: new Date(record.enqueued), position: 12 };
        assert.deepEqual(printed, [inspect(entry), JSON.stringify(entry)]);
        const group = { name: 'media/thumbnails', ...(sent === undefined ? {} : { from: sent }) };
        assert.deepEqual((await answers())[0], [{ protocol, source: { ...contract.opening.source, group }, worker: { grace_period: '20s' } }]);
    })));
});

// --- [SENDS]

await test('a send and a signal reach every shape of a transaction as one statement', { timeout: 10_000 }, async () => {
    const statements: unknown[][] = [];
    const answered = (...statement: unknown[]) => {
        statements.push(statement);
        return String(statement[0]).includes('jobs.signal') ? 2 : 'a1';
    };
    const transactions = [
        { unsafe: (...statement: unknown[]) => Promise.resolve([{ Id: answered(...statement) }]) },
        { query: (...statement: unknown[]) => Promise.resolve({ rows: [{ id: answered(...statement) }] }) },
    ];
    await Promise.all(transactions.map(async (transaction) => {
        const sent = await send(transaction, { ...queue, role: 'sender' }, { order: 9_007_199_254_740_993n }, { key: 'order', delay: '0s', headers: { tenant: 'acme' } });
        assert.deepEqual([sent, await signal(transaction, queue, 'approved')], [{ id: 'a1' }, 2]);
    }));
    const [sending, signalling] = [['uploads', '{"order":9007199254740993}', 'order', '0s', '{"tenant":"acme"}'], ['uploads', 'approved', 'null']];
    assert.deepEqual(Map.groupBy(statements, ([text]) => text).values().map((given) => given.map(([, parameters]) => parameters)).toArray(), [[sending, sending], [signalling, signalling]]);
});

await test('a job carries the trace of its sender to its handler, and a stated header wins', { timeout: 10_000 }, async (context) => {
    const [held, trace] = [new AsyncLocalStorage<Context>(), createContextKey('trace')];
    contexts.setGlobalContextManager({
        active: () => held.getStore() ?? ROOT_CONTEXT,
        with: (entered, run, self, ...given) => held.run(entered, () => run.apply(self, given)),
        bind: (_context, target) => target,
        enable() { return this; },
        disable() { return this; },
    });
    propagation.setGlobalPropagator({
        inject: (active, carrier, setter) => { setter.set(carrier, 'traceparent', String(active.getValue(trace))); },
        extract: (active, carrier, getter) => active.setValue(trace, getter.get(carrier, 'traceparent')),
        fields: () => ['traceparent'],
    });
    context.after(() => {
        contexts.disable();
        propagation.disable();
    });
    const transaction = { query: (_text: string, parameters: readonly unknown[]) => Promise.resolve({ rows: [{ id: parameters.at(-1) }] }) };
    const sent = (headers?: Readonly<Record<string, string>>) =>
        contexts.with(ROOT_CONTEXT.setValue(trace, 'order'), () => send(transaction, { ...queue, role: 'sender' }, null, { headers }));
    assert.deepEqual([await sent(), await sent({ traceparent: 'stated' })], [{ id: '{"traceparent":"order"}' }, { id: '{"traceparent":"stated"}' }]);

    const observed: unknown[] = [];
    const raw = delivered('null', 1, '{"Traceparent":"order"}').toString('latin1');
    await exchanged(context, { turns: [{ engine: [], raw, worker: [null] }, quiet] }, async () => {
        await setImmediate();
        observed.push(contexts.active().getValue(trace));
    });
    assert.deepEqual(observed, ['order']);
});

// --- [PAYLOADS]

await test('a number reaches the handler exactly, and one that cannot be sent exactly is refused before the transaction', { timeout: 10_000 }, async (context) => {
    const huge = 10n ** 310n;
    const payload = `[9007199254740993,{"ids":[9007199254740992,-9007199254740992,-9007199254740993,${huge},-${huge}],"quoted":"9007199254740993"},9007199254740991,-9007199254740991,-0,0.25,1e20,9007199254740992.0]`;
    const observed: unknown[] = [];
    await exchanged(context, { turns: [{ engine: [], raw: delivered(payload).toString('latin1'), worker: [null] }, quiet] }, (job) => { observed.push(job.payload); });
    assert.deepEqual(observed, [[
        9_007_199_254_740_993n,
        { ids: [9_007_199_254_740_992n, -9_007_199_254_740_992n, -9_007_199_254_740_993n, huge, -huge], quoted: '9007199254740993' },
        Number.MAX_SAFE_INTEGER, Number.MIN_SAFE_INTEGER, -0, 0.25, 1e20, 2 ** 53,
    ]]);
    const query = context.mock.fn(() => Promise.resolve({ rows: [] }));
    await Promise.all([2 ** 53, { ids: [1, -(2 ** 53)] }, Number.NaN, { total: Number.NEGATIVE_INFINITY }].map((unsafe) =>
        assert.rejects(send({ query }, { ...queue, role: 'sender' }, unsafe), RangeError)));
    assert.equal(query.mock.callCount(), 0);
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
    const { failure } = await exchanged(context, { turns: [...turns, quiet] }, ({ attempt, headers, payload: received }) => { observed.push({ attempt, headers, received }); });
    assert.ifError(failure);
    assert.deepEqual(observed, lines.map((_, index) => ({
        attempt: 1000 + index,
        headers: { '𐍈': 'north\u2028south\u2029' },
        received: { title: 'one\u2028two\u2029three 𐍈', lines: ['a\r\nb', null, true, { '\u2028': [] }] },
    })));
});
