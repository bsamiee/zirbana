import assert from 'node:assert/strict';
import { once } from 'node:events';
import { test } from 'node:test';
import { setImmediate } from 'node:timers/promises';
import { inspect } from 'node:util';
import { Engine } from 'zirbana/engine';
import { CommitUnknownError, send, signal, subscribe, work, type Outcome, type SubscribeOptions } from 'zirbana/jobs';
import { protocol } from '../../../../sdks/typescript/zirbana/protocol.ts';
import contract from '../../jobs.json' with { type: 'json' };
import { asked, delivery, outcomes, queue, replied, runWorker, scriptEngine, SHUTDOWN, workflow, type Exchange } from './exchange.ts';

// --- [FIXTURES] ------------------------------------------------------------------------

interface Scenario extends Exchange {
    readonly name: string;
    readonly reasons?: readonly string[] | undefined;
    readonly effects?: readonly string[] | undefined;
    readonly results?: readonly unknown[] | undefined;
    readonly fails?: boolean | undefined;
}

type Instruction =
    | 'stop' | 'fail' | 'hold' | 'absorb'
    | { readonly step: string; readonly returns?: unknown; readonly fails?: boolean; readonly asks?: readonly Instruction[] }
    | { readonly sleep: string }
    | { readonly wait: string; readonly timeout: string }
    | { readonly answers: 'postponed' | 'rejected' | 'explained' };

const TIMEOUT = { timeout: 10_000 };
const SCENARIOS: readonly Scenario[] = [...contract.served, ...contract.faulted, ...contract.asked];
const fail = (): never => { throw new RangeError(contract.failure); };

const expectedReply = (answer: unknown) => {
    const { outcome, failed, ...lease } = { ...answer as { readonly outcome?: keyof typeof outcomes; readonly failed?: { readonly reason: 'failed' | 'refused' } } };
    if (failed !== undefined) return { failed: { ...failed, reason: outcomes[failed.reason].retry.reason } };
    return outcome === undefined ? answer : { complete: { ...lease, outcome: outcomes[outcome] } };
};

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CONTRACT]

await Promise.all(SCENARIOS.map(({ name, reasons = [], effects = [], results = [], fails = false, ...exchange }) => test(name, TIMEOUT, async (context) => {
    const report = context.mock.method(console, 'error', () => null);
    const observed: { readonly reasons: unknown[]; readonly effects: string[]; readonly results: unknown[]; readonly raised: unknown[] } = { reasons: [], effects: [], results: [], raised: [] };
    const { failure, answers } = await runWorker(context, exchange, async (job, over, { stop }) => {
        const follow = async (instruction: Instruction): Promise<Outcome | undefined> => {
            if (instruction === 'stop') stop.abort();
            else if (instruction === 'fail') fail();
            else if (typeof instruction === 'string') {
                if (!over.aborted) await once(over, 'abort');
                observed.reasons.push(over.reason);
                if (instruction === 'hold') over.throwIfAborted();
            } else if ('step' in instruction) {
                observed.results.push(await job.step(instruction.step, async () => {
                    observed.effects.push(instruction.step);
                    await Array.fromAsync(instruction.asks ?? [], follow);
                    return instruction.fails === true ? fail() : instruction.returns;
                }));
            } else if ('sleep' in instruction) await job.sleep(instruction.sleep);
            else if ('wait' in instruction) observed.results.push(await job.wait(instruction.wait, { timeout: instruction.timeout }));
            else return outcomes[instruction.answers];
            return undefined;
        };
        const instructions = (job.payload as readonly (readonly Instruction[])[])[job.attempt - 1] ?? [];
        try {
            return (await Array.fromAsync(instructions, follow)).at(-1);
        } catch (error) {
            if (Error.isError(error)) observed.raised.push(error);
            throw error;
        }
    });
    const expected = exchange.turns.map(({ worker }) => worker.map((answer) => expectedReply(answer))).filter((worker) => worker.length > 0);
    assert.deepEqual(answers.map((turn) => new Set(turn)), [[{ protocol, ...contract.opening }], ...expected].map((turn) => new Set<unknown>(turn)));
    const reported = report.mock.calls.flatMap((call) => call.arguments).filter((part) => Error.isError(part));
    assert.deepEqual({ ...observed, raised: reported, fails: failure instanceof Error }, { reasons, effects, results, raised: observed.raised, fails }, String(failure));
})));

// --- [TRANSACTIONS]

await Promise.all((['step', 'completion'] as const).map((name) => test(`a lost commit reply recovers the ${name} without repeating app writes`, TIMEOUT, async (context) => {
    const exchange = contract.transactions[name];
    const statements: string[] = [];
    const transaction = {
        query: (sql: string) => {
            statements.push(sql);
            return Promise.resolve({ rows: [{ applied: true }] });
        },
    };
    const begin = async (update: (tx: typeof transaction) => Promise<void>) => {
        await update(transaction);
        throw new Error('Lost commit reply');
    };
    const reserve = async (tx: typeof transaction) => { await tx.query('UPDATE orders'); };
    const { failure, answers } = await runWorker(context, exchange, async (job) => {
        if (name === 'completion') await job.completeInTransaction(begin, reserve);
        else {
            const result = await job.stepInTransaction('reserve', begin, async (tx) => {
                await reserve(tx);
                return { reserved: 3 };
            });
            assert.deepEqual(result, { reserved: 3 });
        }
    });
    assert.ifError(failure);
    assert.deepEqual(answers.slice(1), exchange.turns.map(({ worker }) => worker).filter((turn) => turn.length > 0));
    assert.deepEqual(statements.map((sql) => sql.split('(')[0]), ['SELECT jobs.open_operation', 'UPDATE orders', name === 'step' ? 'SELECT jobs.finish_step' : 'SELECT jobs.complete']);
})));

await test('catching a failed completion transaction leaves the job for retry', TIMEOUT, async (context) => {
    const exchange = workflow({ engine: [], worker: [null] }, { engine: [replied('recorded', {})], worker: [null] });
    const { answers } = await runWorker(context, exchange, async (job) => {
        await job.completeInTransaction((update) => update({ query: () => Promise.resolve({ rows: [] }) }), fail).catch(() => null);
    });
    assert.deepEqual(answers.at(-1), [{ complete: { id: 'a', delivery: 'a1', outcome: { retry: { delay: null } } } }]);
});

await test('a committed transaction settles the job without a second lookup or a later handler verdict', TIMEOUT, async (context) => {
    const exchange = workflow({ engine: [], worker: [null] }, { engine: [replied('recorded', {})], worker: [null] });
    const transaction = { query: () => Promise.resolve({ rows: [{ applied: true }] }) };
    const { failure, answers } = await runWorker(context, exchange, async (job) => {
        await job.completeInTransaction((write) => write(transaction), () => transaction.query());
        return 'failed' as const;
    });
    assert.ifError(failure);
    assert.deepEqual(answers.slice(1), [[{ check: { delivery: 'a1', request: 1 } }], [{ complete: { id: 'a', delivery: 'a1', outcome: 'completed' } }]]);
});

await test('a lost commit and a failed lookup leave the outcome unknown', TIMEOUT, async (context) => {
    const transaction = { query: () => Promise.resolve({ rows: [{ applied: true }] }) };
    const update = context.mock.fn(() => Promise.resolve());
    const commit = new Error('Lost commit reply');
    const observed: unknown[] = [];
    const { failure, answers } = await runWorker(context, workflow(
        { engine: [], worker: [null] },
        { engine: [replied('recorded', {})], worker: [null] },
        { engine: [{ refused: { delivery: 'a1', request: 2, reason: 'Unavailable' } }], worker: [null] },
    ), async (job) => {
        await job.completeInTransaction(async (write) => {
            await write(transaction);
            throw commit;
        }, update).catch((error: unknown) => observed.push(error));
    });
    assert.ifError(failure);
    const [error] = observed;
    assert.ok(error instanceof CommitUnknownError && error.cause instanceof AggregateError);
    assert.deepEqual([error.job, error.delivery, error.cause.errors[0], update.mock.callCount()], ['a', 'a1', commit, 1]);
    assert.deepEqual(answers.at(-1), [{ complete: { id: 'a', delivery: 'a1', outcome: { retry: { delay: null } } } }]);
});

// --- [EXTERNAL_EFFECTS]

await test(contract.external.recovered.name, TIMEOUT, async (context) => {
    const exchange = contract.external.recovered;
    const seen: unknown[] = [];
    const { failure, answers } = await runWorker(context, exchange, async (job) => {
        const payment = await job.stepExternal('charge', (key, receipt) => {
            seen.push([key, receipt].join(' '));
            return { result: { amount: 7 }, receipt };
        }, fail);
        seen.push(payment);
    });
    assert.ifError(failure);
    assert.deepEqual(answers.slice(1), exchange.turns.map(({ worker }) => worker).filter((turn) => turn.length > 0));
    assert.deepEqual(seen, [...exchange.effects, ...exchange.results]);
});

await test('a cancelled lookup cannot start a new charge even if it returns absent', TIMEOUT, async (context) => {
    const charge = context.mock.fn(() => ({ result: null }));
    const { failure, answers } = await runWorker(context, workflow(
        { engine: [], worker: [null] },
        { engine: [replied('recorded', { effect: { key: 'charge', unknown: true } })], worker: ['shutdown'] },
        { engine: [{ cancel: { delivery: 'a1', reason: 'lost' } }], worker: [null] },
    ), async (job, over, { stop }) => {
        await job.stepExternal('charge', async () => {
            stop.abort();
            await once(over, 'abort');
            return 'absent' as const;
        }, charge);
    });
    assert.ifError(failure);
    assert.equal(charge.mock.callCount(), 0);
    assert.deepEqual(answers.at(-1), [{ complete: { id: 'a', delivery: 'a1', outcome: { retry: { delay: null } } } }]);
});

// --- [SHUTDOWN]

await test('work settles after the cleanup of a handler whose engine has gone', TIMEOUT, async (context) => {
    let cleaned = false;
    const exchange = { turns: [{ engine: [], raw: delivery('null').toString('latin1'), worker: [] }], status: 3 };
    const { failure } = await runWorker(context, exchange, async (_job, over, { closed }) => {
        await once(over, 'abort');
        await closed;
        await setImmediate();
        cleaned = true;
    });
    assert.match(String(failure), /status 3/u);
    assert.ok(cleaned);
});

await test('a worker names the line that ended it, and a queue whose engine cannot start', TIMEOUT, async (context) => {
    const { failure } = await runWorker(context, { turns: [{ engine: [{ greeting: 'hello' }], worker: [] }], status: null }, () => 'failed');
    assert.match(String(failure), /worker of uploads stopped: The engine wrote \{ greeting: 'hello' \}/u);
    const unstarted = work(queue, () => 'failed', { engine: new Engine({ executable: '/absent' }), signal: new AbortController().signal });
    await assert.rejects(unstarted, (error: unknown) => /worker of uploads could not start[^]*spawn \/absent ENOENT/u.test(inspect(error)));
});

// --- [WORKFLOWS]

await test('each call is asked for as the handler makes it, and the end of the job waits for all of them', TIMEOUT, async (context) => {
    const paid = new Date(0);
    const { answers } = await runWorker(context, workflow(
        { engine: [], worker: [null, null, null] },
        { engine: [replied('recorded', {})], worker: [null, null] },
        { engine: [replied('recorded', { request: 5 })], worker: [null] },
        { engine: [replied('recorded', { request: 4 }), replied('recorded', { request: 2 })], worker: [null, null] },
        { engine: [5, 4, 2].map((request) => replied('recorded', { request, result: null })), worker: [null] },
        { engine: [replied('recorded', { result: null }), replied('recorded', { request: 3, result: true })], worker: [null] },
    ), ({ step, sleep }) => {
        const order = () => Promise.all([step('mail', () => null), step('charge', () => ({ id: 9_007_199_254_740_993n, paid }))]);
        void Promise.all([step('order', order), step('audit', () => setImmediate()), sleep('1h')]);
    });
    assert.deepEqual(answers.slice(1).map((turn) => new Set(turn)), [
        [asked('step', 'order'), asked('step', 'audit', { request: 2 }), asked('sleep', 'sleep', { request: 3, delay: '1h' })],
        [asked('step', 'mail', { request: 4, within: 1 }), asked('step', 'charge', { request: 5, within: 1 })],
        [asked('step', 'charge', { request: 5, within: 1, result: { id: 9_007_199_254_740_993n, paid: paid.toISOString() } })],
        [asked('step', 'mail', { request: 4, within: 1, result: null }), asked('step', 'audit', { request: 2, result: null })],
        [asked('step', 'order', { result: [null, null] })],
        [{ complete: { id: 'a', delivery: 'a1', outcome: 'completed' } }],
    ].map((turn) => new Set<unknown>(turn)));
});

await test('a step that fails leaves the one beside it time to be recorded', TIMEOUT, async (context) => {
    context.mock.method(console, 'error', () => null);
    const { answers } = await runWorker(context, workflow(
        { engine: [], worker: [null, null] },
        { engine: [replied('recorded', {}), replied('recorded', { request: 2 })], worker: [null, null] },
        { engine: [replied('recorded', { request: 2, result: null })], worker: [null] },
    ), async ({ step }) => {
        await Promise.all([step('charge', fail), step('mail', () => setImmediate())]);
    });
    assert.deepEqual(answers.slice(2), [
        [replied('failed', { reason: contract.failure }), asked('step', 'mail', { request: 2, result: null })],
        [{ complete: { id: 'a', delivery: 'a1', outcome: outcomes.failed } }],
    ]);
});

await test('a handler that passes over a failed step, or answers something of its own, leaves the verdict to the engine', TIMEOUT, async (context) => {
    const { answers } = await runWorker(context, workflow({ engine: [], worker: [null] }, { engine: [replied('recorded', {})], worker: [null, null] }), async ({ step }) => {
        await step('charge', fail).catch(() => null);
        return { status: 200 } as never;
    });
    assert.deepEqual(answers.at(-1), [replied('failed', { reason: contract.failure }), { complete: { id: 'a', delivery: 'a1', outcome: 'completed' } }]);
});

await test('a suspended handler reaches no catch, and its signal tells it to let go', TIMEOUT, async (context) => {
    const reached: unknown[] = [];
    await runWorker(context, workflow({ engine: [], worker: [null] }, { engine: [{ cancel: { id: 'a', delivery: 'a1', attempt: 1, reason: 'suspended' } }], worker: [] }), async (job, over) => {
        over.addEventListener('abort', () => { reached.push(over.reason); });
        reached.push(await job.sleep('1h').catch(() => 'caught'));
    });
    assert.deepEqual(reached, ['suspended']);
});

// --- [STREAMS]

await test('a consumer of a stream reads with the group of its app, and a record prints without its headers and payload', TIMEOUT, async (context) => {
    const stream = { name: queue.name, url: queue.url, poolUrl: queue.poolUrl, app: 'media' };
    const record = { id: 'a', delivery: 'a1', attempt: 1, enqueued: '2026-12-24T08:00:01Z', position: 12, headers: { token: 'x' }, payload: { card: '4242' } };
    await Promise.all(([[12, { at: 12 }], ['end', 'end'], [undefined, undefined]] as const).map(([from, sent]) => context.test(String(from), async (row) => {
        const { path, answers } = await scriptEngine(row, { turns: [{ engine: [{ work: record }], worker: [null] }, SHUTDOWN] });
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

await test('a send and a signal reach every shape of a transaction as one statement', TIMEOUT, async () => {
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
        const sent = await send(transaction, { ...queue, role: 'sender' }, { order: 9_007_199_254_740_993n }, { key: 'order', delay: '0s', headers: { tenant: 'acme' }, keyRetention: '7d' });
        assert.deepEqual([sent, await signal(transaction, queue, 'approved')], [{ id: 'a1' }, 2]);
    }));
    const [sending, signalling] = [['uploads', '{"order":9007199254740993}', 'order', '0s', '{"tenant":"acme"}', '7d'], ['uploads', 'approved', 'null']];
    assert.deepEqual(Map.groupBy(statements, ([text]) => text).values().map((given) => given.map(([, parameters]) => parameters)).toArray(), [[sending, sending], [signalling, signalling]]);
});

// --- [PAYLOADS]

await test('a number reaches the handler exactly, and one that cannot be sent exactly is refused before the transaction', TIMEOUT, async (context) => {
    const huge = 10n ** 310n;
    const payload = `[9007199254740993,{"ids":[9007199254740992,-9007199254740992,-9007199254740993,${huge},-${huge}],"quoted":"9007199254740993"},9007199254740991,-9007199254740991,-0,0.25,1e20,9007199254740992.0]`;
    const observed: unknown[] = [];
    await runWorker(context, { turns: [{ engine: [], raw: delivery(payload).toString('latin1'), worker: [null] }, SHUTDOWN] }, (job) => { observed.push(job.payload); });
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

await test('a delivery reaches its handler whole wherever reads cut its line', TIMEOUT, async (context) => {
    const payload = '{"title":"one\u2028two\u2029three 𐍈","lines":["a\\r\\nb",null,true,{"\u2028":[]}]}';
    const line = (attempt: number, padding = '') => delivery(padding + payload, attempt, '{"𐍈":"north\u2028south\u2029"}');
    const cuts = Array.from(line(1000), (_, cut) => ({ cut, bytes: line(1000 + cut) }));
    const lines = [...cuts, { cut: 0, bytes: line(1000 + cuts.length, ' '.repeat(2 ** 18)) }];
    const observed: unknown[] = [];
    const turns = lines.map(({ cut, bytes }, index) => {
        const next = lines.at(index + 1);
        const raw = Buffer.concat([bytes.subarray(cut), ...(next === undefined ? [] : [next.bytes.subarray(0, next.cut)])]);
        return { engine: [], raw: raw.toString('latin1'), worker: [null] };
    });
    const { failure } = await runWorker(context, { turns: [...turns, SHUTDOWN] }, ({ attempt, headers, payload: received }) => { observed.push({ attempt, headers, received }); });
    assert.ifError(failure);
    assert.deepEqual(observed, lines.map((_, index) => ({
        attempt: 1000 + index,
        headers: { '𐍈': 'north\u2028south\u2029' },
        received: { title: 'one\u2028two\u2029three 𐍈', lines: ['a\r\nb', null, true, { '\u2028': [] }] },
    })));
});
