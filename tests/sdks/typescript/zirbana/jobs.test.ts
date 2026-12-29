import assert from 'node:assert/strict';
import { once } from 'node:events';
import { test } from 'node:test';
import { setImmediate } from 'node:timers/promises';
import { Engine } from 'zirbana/engine';
import { CommitUnknownError, type EffectOutcome, EffectUnknownError, send, signal, subscribe, work, type Job, type Outcome } from 'zirbana/jobs';
import { protocol } from '../../../../sdks/typescript/zirbana/protocol.ts';
import contract from '../../jobs.json' with { type: 'json' };
import { asked, delivery, outcomes, parseReply, queue, replied, runWorker, scriptEngine, SHUTDOWN, workflow, type Exchange } from './exchange.ts';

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
const RETRY = [{ complete: { id: 'a', delivery: 'a1', outcome: outcomes.cancelled } }];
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
    assert.deepEqual(answers, [[{ protocol, ...contract.opening }], ...expected]);
    const reported = report.mock.calls.flatMap((call) => call.arguments).filter((part) => Error.isError(part));
    assert.deepEqual({ ...observed, raised: reported, fails: failure instanceof Error }, { reasons, effects, results, raised: observed.raised, fails }, String(failure));
})));

// --- [TRANSACTIONS]

await test('a transaction factory retry cannot reserve a second charge after a rollback', TIMEOUT, async (context) => {
    const charges: string[] = [];
    const rollback = new Error('Serialization failure');
    const failures: unknown[] = [];
    const first = crypto.randomUUID();
    const transaction = { query: () => Promise.resolve({ rows: [{}] }) };
    const begin = (update: (tx: typeof transaction) => Promise<void>) => update(transaction).catch(() => update(transaction));
    const { failure, answers } = await runWorker(context, workflow(
        { engine: [], worker: [null] },
        { engine: [replied('recorded', { step: 'reserve' })], worker: [null] },
        { engine: [replied('recorded', { request: 2, step: first, effect: { key: first, unknown: false } })], worker: [null] },
        { engine: [replied('recorded', { request: 2, result: null })], worker: [null, null, null] },
    ), async (job) => {
        await job.stepInTransaction('reserve', begin, async () => {
            await job.stepExternal('charge', fail, (key) => {
                charges.push(key);
                return { result: null };
            });
            throw rollback;
        }).catch((error: unknown) => failures.push(error));
        return { retry: {} };
    });
    assert.ifError(failure);
    assert.deepEqual(charges, [first]);
    const [error] = failures;
    assert.ok(error instanceof TypeError);
    assert.equal(error.cause, rollback);
    assert.partialDeepStrictEqual(answers.at(-1), [replied('decoded', { request: 2 }), replied('failed', {}), ...RETRY]);
});

await Promise.all([
    { phase: 'waiting for a connection', started: false },
    { phase: 'opening the job', started: true },
].map(({ phase, started }) => test(`a failure while ${phase} prevents app writes after the delivery ended`, TIMEOUT, async (context) => {
    const connection = Promise.withResolvers<{ rows: { applied: boolean }[] }>();
    const transaction = { query: () => connection.promise };
    const opening = new Error('Connection lost');
    const deferred = Promise.withResolvers<() => Promise<void>>();
    const writes: string[] = [];
    const { failure, answers } = await runWorker(context, workflow(
        { engine: [], worker: [null] },
        { engine: [replied('recorded', {})], worker: [null] },
    ), async (job) => {
        await job.completeInTransaction((write) => {
            const pending = started ? write(transaction) : undefined;
            deferred.resolve(() => pending ?? write(transaction));
            return Promise.reject(opening);
        }, () => { writes.push(job.id); }).catch(() => null);
    });
    assert.ifError(failure);
    const late = await deferred.promise;
    connection.resolve({ rows: [{ applied: true }] });
    await assert.rejects(late(), (error: unknown) => error === opening);
    assert.deepEqual(writes, []);
    assert.deepEqual(answers.at(-1), RETRY);
})));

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
    assert.deepEqual(answers.at(-1), RETRY);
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
    assert.deepEqual(answers.at(-1), RETRY);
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

await test('an ambiguous reservation requires lookup and a receipt alone leaves the charge pending', TIMEOUT, async (context) => {
    const key = crypto.randomUUID();
    const receipt = crypto.randomUUID();
    const supplier = () => parseReply(JSON.stringify({ receipt })) as EffectOutcome<null>;
    const charge = context.mock.fn(supplier);
    const errors: unknown[] = [];
    const { failure, answers } = await runWorker(context, workflow(
        { engine: [], worker: [null] },
        { engine: [replied('recorded', { step: key, effect: { key } })], worker: [null] },
        { engine: [replied('recorded', { step: key, effect: { key, unknown: true, receipt } })], worker: [null, null] },
    ), async (job) => {
        await job.stepExternal('charge', supplier, charge).catch((error: unknown) => errors.push(error));
        return { retry: {} };
    });
    assert.ifError(failure);
    assert.equal(charge.mock.callCount(), 0);
    assert.deepEqual(answers[2], [asked('step', 'charge', { external: true, receipt })]);
    const [error] = errors;
    assert.ok(error instanceof EffectUnknownError);
    assert.deepEqual([error.key, error.receipt], [key, receipt]);
    assert.partialDeepStrictEqual(answers.at(-1), [replied('failed', {}), ...RETRY]);
});

await test('a malformed dispatch receipt leaves the previous receipt available for recovery', TIMEOUT, async (context) => {
    const key = crypto.randomUUID();
    const receipt = crypto.randomUUID();
    const lookups: [string, string | undefined][] = [];
    const supplier: object = { receipt: 71n };
    const charges: string[] = [];
    const errors: unknown[] = [];
    const { failure, answers } = await runWorker(context, workflow(
        { engine: [], worker: [null] },
        { engine: [replied('recorded', { step: key, effect: { key, unknown: false, receipt } })], worker: [null, null] },
    ), async (job) => {
        await job.stepExternal('charge', (reserved, saved) => {
            lookups.push([reserved, saved]);
            return 'absent' as const;
        }, (reserved) => {
            charges.push(reserved);
            return { result: null, ...supplier };
        }).catch((error: unknown) => errors.push(error));
        return { retry: {} };
    });
    assert.ifError(failure);
    assert.deepEqual({ lookups, charges }, { lookups: [[key, receipt]], charges: [key] });
    const [error] = errors;
    assert.ok(error instanceof EffectUnknownError);
    assert.deepEqual([error.key, error.receipt], [key, receipt]);
    assert.partialDeepStrictEqual(answers.at(-1), [replied('failed', {}), ...RETRY]);
});

await test('a drain during lookup prevents dispatch even when the supplier confirms absence', TIMEOUT, async (context) => {
    const charge = context.mock.fn(() => ({ result: null }));
    const shutdown = new Error('Worker draining');
    const observed: unknown[] = [];
    const { failure, answers } = await runWorker(context, workflow(
        { engine: [], worker: [null] },
        { engine: [replied('recorded', { step: 'charge', effect: { key: 'charge', unknown: true } })], worker: ['shutdown', null, null] },
    ), async (job, _over, { stop }) => {
        await job.stepExternal('charge', () => {
            stop.abort(shutdown);
            return 'absent' as const;
        }, charge).catch((error: unknown) => observed.push(error));
        return { retry: {} };
    });
    assert.ifError(failure);
    assert.equal(charge.mock.callCount(), 0);
    const [error] = observed;
    assert.ok(error instanceof EffectUnknownError);
    assert.equal(error.cause, shutdown);
    assert.partialDeepStrictEqual(answers.at(-1), ['shutdown', replied('failed', {}), ...RETRY]);
});

await test('a charge that finishes after lease loss retains its key and receipt for reconciliation', TIMEOUT, async (context) => {
    const charged = new Map<string, string>();
    const observed: unknown[] = [];
    const { failure, answers } = await runWorker(context, workflow(
        { engine: [], worker: [null] },
        { engine: [replied('recorded', { step: 'order', effect: { key: 'order', unknown: false } })], worker: ['shutdown'] },
        { engine: [{ cancel: { delivery: 'a1', reason: 'lost' } }], worker: [null] },
    ), async (job, over, { stop }) => {
        await job.stepExternal('charge', fail, async (key) => {
            stop.abort();
            await once(over, 'abort');
            const receipt = crypto.randomUUID();
            charged.set(key, receipt);
            return { result: null, receipt };
        }).catch((error: unknown) => observed.push(error));
    });
    assert.ifError(failure);
    const [error] = observed;
    assert.ok(error instanceof EffectUnknownError);
    assert.deepEqual([[error.key, error.receipt]], [...charged]);
    assert.deepEqual(answers.at(-1), RETRY);
});

// --- [SHUTDOWN]

await test('work settles after the cleanup of a handler whose engine has gone', TIMEOUT, async (context) => {
    const released: unknown[] = [];
    const exchange = { turns: [{ engine: [], raw: delivery('null').toString('latin1'), worker: [] }], status: 3 };
    const { path, answers } = await scriptEngine(context, exchange);
    const engine = new Engine({ directory: path, executable: process.execPath });
    const worker = work(queue, async (job, over) => {
        await once(over, 'abort');
        const reason: unknown = over.reason;
        released.push({ delivery: job.delivery, reason, requests: await answers() });
    }, { engine });
    await assert.rejects(worker, { cause: { status: exchange.status, signal: null } });
    assert.deepEqual(released, [{ delivery: 'a1', reason: 'lost', requests: [[{ protocol, source: contract.opening.source, worker: {} }]] }]);
});

await test('a worker keeps the system error of an unavailable engine', TIMEOUT, async () => {
    const executable = '/absent';
    await assert.rejects(work(queue, fail, { engine: new Engine({ executable }) }), (error: unknown) =>
        Error.isError(error) && Error.isError(error.cause) && 'code' in error.cause && error.cause.code === 'ENOENT'
        && 'path' in error.cause && error.cause.path === executable);
});

// --- [WORKFLOWS]

await test('each call is asked for as the handler makes it, and the end of the job waits for all of them', TIMEOUT, async (context) => {
    const paid = new Date(0);
    const { answers } = await runWorker(context, workflow(
        { engine: [], worker: [null, null, null] },
        { engine: [replied('recorded', { step: 'order' })], worker: [null, null] },
        { engine: [replied('recorded', { request: 5, step: 'charge' })], worker: [null] },
        { engine: [replied('recorded', { request: 4, step: 'mail' }), replied('recorded', { request: 2, step: 'audit' })], worker: [null, null] },
        { engine: [5, 4, 2].map((request) => replied('recorded', { request, result: null })), worker: [null, null, null, null] },
        { engine: [replied('recorded', { result: null }), replied('recorded', { request: 3, result: true })], worker: [null, null, null] },
    ), ({ step, sleep }) => {
        const order = () => Promise.all([step('mail', () => null), step('charge', () => ({ id: 9_007_199_254_740_993n, paid }))]);
        void Promise.all([step('order', order), step('audit', () => setImmediate()), sleep('1h')]);
    });
    assert.deepEqual(answers.slice(1).map((turn) => new Set(turn)), [
        [asked('step', 'order'), asked('step', 'audit', { request: 2 }), asked('sleep', 'sleep', { request: 3, delay: '1h' })],
        [asked('step', 'mail', { request: 4, within: 1 }), asked('step', 'charge', { request: 5, within: 1 })],
        [asked('step', 'charge', { request: 5, within: 1, result: { id: 9_007_199_254_740_993n, paid: paid.toISOString() } })],
        [asked('step', 'mail', { request: 4, within: 1, result: null }), asked('step', 'audit', { request: 2, result: null })],
        [...[5, 4, 2].map((request) => replied('decoded', { request })), asked('step', 'order', { result: [null, null] })],
        [replied('decoded', {}), replied('decoded', { request: 3 }), { complete: { id: 'a', delivery: 'a1', outcome: 'completed' } }],
    ].map((turn) => new Set<unknown>(turn)));
});

await test('a step that fails leaves the one beside it time to be recorded', TIMEOUT, async (context) => {
    context.mock.method(console, 'error', () => null);
    const { answers } = await runWorker(context, workflow(
        { engine: [], worker: [null, null] },
        { engine: [replied('recorded', { step: 'charge' }), replied('recorded', { request: 2, step: 'mail' })], worker: [null, null] },
        { engine: [replied('recorded', { request: 2, result: null })], worker: [null, null] },
    ), async ({ step }) => {
        await Promise.all([step('charge', fail), step('mail', () => setImmediate())]);
    });
    assert.deepEqual(answers.slice(2), [
        [replied('failed', { reason: contract.failure }), asked('step', 'mail', { request: 2, result: null })],
        [replied('decoded', { request: 2 }), { complete: { id: 'a', delivery: 'a1', outcome: outcomes.failed } }],
    ]);
});

await test('a caught step failure reaches the engine before the handler completes', TIMEOUT, async (context) => {
    const { answers } = await runWorker(context, workflow({ engine: [], worker: [null] }, { engine: [replied('recorded', { step: 'charge' })], worker: [null, null] }), async ({ step }) => {
        await step('charge', fail).catch(() => null);
    });
    assert.deepEqual(answers.at(-1), [replied('failed', { reason: contract.failure }), { complete: { id: 'a', delivery: 'a1', outcome: 'completed' } }]);
});

await test('a second opening fails the step instead of returning an unrecorded result', TIMEOUT, async (context) => {
    const opened = replied('recorded', { step: 'order' });
    const errors: unknown[] = [];
    const { answers, failure } = await runWorker(context, workflow(
        { engine: [], worker: [null] },
        { engine: [opened], worker: [null] },
        { engine: [opened], worker: [null, null] },
    ), async (job) => {
        await job.step('order', () => job.id).catch((error: unknown) => errors.push(error));
        return { retry: {} };
    });
    assert.ifError(failure);
    assert.ok(errors[0] instanceof TypeError);
    assert.partialDeepStrictEqual(answers.at(-1), [replied('failed', {}), ...RETRY]);
});

await Promise.all([
    { name: 'an unreadable wait result', reply: replied('recorded', { request: 2, result: false }) },
    { name: 'a refusal containing a timeout but no reason', reply: { refused: { delivery: 'a1', request: 2, result: 'timeout' } } },
].map(({ name, reply }) => test(`${name} fails the original request without acknowledging it`, TIMEOUT, async (context) => {
    const errors: unknown[] = [];
    const { answers, failure } = await runWorker(context, workflow(
        { engine: [], worker: [null] },
        { engine: [replied('recorded', { result: true })], worker: [null, null] },
        { engine: [reply], worker: [null, null] },
    ), async (job) => {
        await job.sleep('1h');
        await job.wait('approved', { timeout: '1h' }).catch((error: unknown) => errors.push(error));
        return { retry: {} };
    });
    assert.ifError(failure);
    const [error] = errors;
    assert.ok(error instanceof TypeError);
    assert.partialDeepStrictEqual(answers.at(-1), [replied('failed', { request: 2 }), ...RETRY]);
})));

await test('a suspended handler reaches no catch, and its signal tells it to let go', TIMEOUT, async (context) => {
    const reached: unknown[] = [];
    await runWorker(context, workflow({ engine: [], worker: [null] }, { engine: [{ cancel: { id: 'a', delivery: 'a1', attempt: 1, reason: 'suspended' } }], worker: [] }), async (job, over) => {
        over.addEventListener('abort', () => { reached.push(over.reason); });
        reached.push(await job.sleep('1h').catch(() => 'caught'));
    });
    assert.deepEqual(reached, ['suspended']);
});

// --- [STREAMS]

await test('a new group resumes at the exact delivered position and the job log omits headers and payload', TIMEOUT, async (context) => {
    const stream = { name: queue.name, url: queue.url, poolUrl: queue.poolUrl, app: 'media' };
    const large = 9_007_199_254_740_993n;
    await context.test('a rounded offset fails before an engine starts', async (row) => {
        const engine = new Engine();
        const start = row.mock.method(engine, 'start', fail);
        await assert.rejects(subscribe(stream, 'thumbnails', fail, { engine, from: Number(large) }), RangeError);
        assert.equal(start.mock.callCount(), 0);
    });
    await Promise.all(([[12, 'end'], [large, undefined]] as const).map(([position, from]) => context.test(String(position), async (row) => {
        const record = { id: 'a', delivery: 'a1', attempt: 1, enqueued: '2026-12-24T08:00:01Z' };
        const raw = `${JSON.stringify({ work: { ...record, position: JSON.rawJSON(String(position)), headers: { token: 'x' }, payload: { card: '4242' } } })}\n`;
        const source = await scriptEngine(row, { turns: [{ engine: [], raw, worker: [null] }, SHUTDOWN] });
        const target = await scriptEngine(row, { turns: [SHUTDOWN] });
        const engine = (directory: string) => new Engine({ directory, executable: process.execPath });
        const jobs: Job[] = [];
        await subscribe(stream, 'thumbnails', (job) => { jobs.push(job); }, { engine: engine(source.path), from, grace: '20s' });
        const [job] = jobs;
        assert.ok(job);
        await subscribe(stream, 'copies', fail, { engine: engine(target.path), from: job.position });
        assert.deepEqual(parseReply(JSON.stringify(job)), { ...record, enqueued: new Date(record.enqueued).toISOString(), position });
        const group = { name: 'media/thumbnails', ...(from === undefined ? {} : { from }) };
        assert.deepEqual((await source.answers())[0], [{ protocol, source: { ...contract.opening.source, group }, worker: { grace_period: '20s' } }]);
        assert.deepEqual((await target.answers())[0], [{ protocol, source: { ...contract.opening.source, group: { name: 'media/copies', from: { at: position } } }, worker: {} }]);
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
