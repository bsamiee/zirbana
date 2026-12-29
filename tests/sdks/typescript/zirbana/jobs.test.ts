import assert from 'node:assert/strict';
import { once } from 'node:events';
import { test } from 'node:test';
import { setImmediate } from 'node:timers/promises';
import type { MessageSchema, Payload } from 'zirbana/connections';
import { Engine } from 'zirbana/engine';
import { CommitUnknownError, type EffectOutcome, EffectUnknownError, send, signal, subscribe, work, type Job, type Outcome } from 'zirbana/jobs';
import { protocol } from '../../../../sdks/typescript/zirbana/protocol.ts';
import contract from '../../jobs.json' with { type: 'json' };
import messages from '../../messages.json' with { type: 'json' };
import { answered, called, delivery, ended, opened, outcomes, parseReply, queue, runWorker, scriptEngine, SHUTDOWN, workflow, type Exchange } from './exchange.ts';

// --- [FIXTURES] ------------------------------------------------------------------------

interface Scenario extends Exchange {
    readonly name: string;
    readonly reasons?: readonly string[] | undefined;
    readonly effects?: readonly string[] | undefined;
    readonly results?: readonly unknown[] | undefined;
    readonly fails?: boolean | undefined;
}

interface Table {
    readonly name: string;
    readonly schema: MessageSchema;
    readonly admitted: readonly unknown[];
    readonly refused: readonly { readonly payload: unknown; readonly path: string; readonly reason: string }[];
}

type Instruction =
    | 'stop' | 'fail' | 'hold' | 'absorb'
    | { readonly step: string; readonly returns?: unknown; readonly fails?: boolean; readonly asks?: readonly Instruction[] }
    | { readonly effect: string; readonly asks?: readonly Instruction[]; readonly lookup?: EffectOutcome<unknown> | 'absent'; readonly dispatch?: EffectOutcome<unknown> }
    | { readonly sleep: string }
    | { readonly wait: string; readonly timeout: string }
    | { readonly answers: 'postponed' | 'rejected' | 'explained' };

const TIMEOUT = { timeout: 10_000 };
const COMPLETED = { complete: { delivery: 'a1', outcome: 'completed' } };
const RETRY = [{ complete: { delivery: 'a1', outcome: outcomes.cancelled } }];
const SCENARIOS: readonly Scenario[] = [...contract.served, ...contract.faulted, ...contract.asked];
const TABLES: readonly Table[] = messages;
const fail = (): never => { throw new RangeError(contract.failure); };
const open = (name: string, request = 1, within?: number) => called({ open: { ...(within === undefined ? {} : { within }), operation: { step: { name } } } }, request);

const expectedReply = (answer: unknown) => {
    const { outcome, end, ...lease } = { ...answer as { readonly outcome?: keyof typeof outcomes; readonly end?: { readonly failure?: { readonly reason: 'failed' | 'refused' | 'uncertain' } } } };
    if (end?.failure !== undefined) return { end: { ...end, failure: { reason: outcomes[end.failure.reason].retry.reason } } };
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
            } else if ('effect' in instruction) {
                const supply = <Reply>(call: string, reply: Reply | undefined) => async (...reserved: readonly (string | undefined)[]): Promise<Reply> => {
                    observed.effects.push([call, ...reserved].filter((part) => part !== undefined).join(' '));
                    await Array.fromAsync(instruction.asks ?? [], follow);
                    return reply ?? fail();
                };
                observed.results.push(await job.stepExternal(instruction.effect, supply('lookup', instruction.lookup), supply('dispatch', instruction.dispatch)));
            } else if ('sleep' in instruction) {
                await job.sleep(instruction.sleep).catch((error: unknown) => {
                    if (over.aborted) observed.reasons.push(over.reason);
                    throw error;
                });
            }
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
        { engine: [opened('reserve')], worker: [null] },
        { engine: [opened(first, 2)], worker: [null] },
        { engine: [opened(first, 2)], worker: [null] },
        { engine: [answered({ recorded: null }, 2)], worker: [null, null, null] },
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
    assert.partialDeepStrictEqual(answers.at(-1), [ended(2), ended(1, {}), ...RETRY]);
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
        { engine: [opened('completion')], worker: [null, null] },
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
    assert.deepEqual(answers.at(-1), [ended(1, { reason: opening.message }), COMPLETED]);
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

await test('a transaction that finds unread steps reports the state of its statement', TIMEOUT, async (context) => {
    const exchange = contract.transactions.divergence;
    const refusal = Object.assign(new Error('unread steps'), { code: 'JB004' });
    const query = (sql: string) => sql.includes('jobs.complete') ? Promise.reject(refusal) : Promise.resolve({ rows: [] });
    const { answers } = await runWorker(context, exchange, async (job) => {
        await job.completeInTransaction((update) => update({ query }).catch((cause: unknown) => { throw new Error('', { cause }); }), () => null).catch(() => null);
    });
    const [refused, completed] = answers.at(-1) ?? [];
    assert.partialDeepStrictEqual(refused, { end: { failure: { code: 'JB004' } } });
    assert.deepEqual(completed, exchange.turns[1]?.worker.at(-1));
});

await Promise.all([
    { cause: 'a refusal of PostgreSQL', code: '23505', lookups: [] },
    { cause: 'a shutdown of PostgreSQL', code: '57P01', lookups: [called('read')] },
    { cause: 'a broken pipe', code: 'EPIPE', lookups: [called('read')] },
].map(({ cause, code, lookups }) => test(`a commit that fails with ${cause} is ${lookups.length === 0 ? 'its own error at once' : 'looked up'}`, TIMEOUT, async (context) => {
    const refusal = Object.assign(new Error('commit failed'), { code });
    const transaction = { query: () => Promise.resolve({ rows: [{ applied: true }] }) };
    const observed: unknown[] = [];
    const { answers } = await runWorker(context, workflow(
        { engine: [], worker: [null] },
        ...lookups.length === 0 ? [] : [{ engine: [opened('completion')], worker: lookups }],
        { engine: [opened('completion')], worker: [null, null] },
    ), async (job) => {
        await job.completeInTransaction(async (write) => {
            await write(transaction);
            throw refusal;
        }, () => null).catch((error: unknown) => observed.push(error));
    });
    assert.deepEqual(observed, [refusal]);
    assert.partialDeepStrictEqual(answers.slice(2), [...lookups.map((lookup) => [lookup]), [ended(1, { reason: 'commit failed' }), COMPLETED]]);
})));

await test('a committed transaction ends its call without a second lookup', TIMEOUT, async (context) => {
    const exchange = workflow({ engine: [], worker: [null] }, { engine: [opened('completion')], worker: [null, null] });
    const transaction = { query: () => Promise.resolve({ rows: [{ applied: true }] }) };
    const { failure, answers } = await runWorker(context, exchange, async (job) => {
        await job.completeInTransaction((write) => write(transaction), () => transaction.query());
    });
    assert.ifError(failure);
    assert.deepEqual(answers.slice(1), [[called({ open: { operation: 'completion' } })], [ended(), COMPLETED]]);
});

await test('a lost commit and a failed lookup leave the outcome unknown', TIMEOUT, async (context) => {
    const transaction = { query: () => Promise.resolve({ rows: [{ applied: true }] }) };
    const update = context.mock.fn(() => Promise.resolve());
    const commit = new Error('Lost commit reply');
    const observed: unknown[] = [];
    const { failure, answers } = await runWorker(context, workflow(
        { engine: [], worker: [null] },
        { engine: [opened('completion')], worker: [null] },
        { engine: [{ refused: { delivery: 'a1', request: 1, reason: 'Unavailable' } }], worker: [null, null] },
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
    assert.partialDeepStrictEqual(answers.at(-1), [ended(1, {}), COMPLETED]);
});

// --- [EXTERNAL_EFFECTS]

await test('a charge that finishes after lease loss retains its key and receipt for reconciliation', TIMEOUT, async (context) => {
    const charged = new Map<string, string>();
    const observed: unknown[] = [];
    const { failure } = await runWorker(context, workflow(
        { engine: [], worker: [null] },
        { engine: [opened('order')], worker: [null] },
        { engine: [opened('order')], worker: ['shutdown'] },
        { engine: [{ revoke: { delivery: 'a1', reason: 'lost' } }], worker: [] },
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
        { engine: [opened('order')], worker: [null, null] },
        { engine: [opened('charge', 5)], worker: [null] },
        { engine: [opened('mail', 4), opened('audit', 2)], worker: [null, null] },
        { engine: [5, 4, 2].map((request) => answered({ recorded: null }, request)), worker: [null, null, null, null] },
        { engine: [answered({ recorded: null }), answered({ recorded: true }, 3)], worker: [null, null, null] },
    ), ({ step, sleep }) => {
        const order = () => Promise.all([step('mail', () => null), step('charge', () => ({ id: 9_007_199_254_740_993n, paid }))]);
        void Promise.all([step('order', order), step('audit', () => setImmediate()), sleep('1h')]);
    });
    assert.deepEqual(answers.slice(1).map((turn) => new Set(turn)), [
        [open('order'), open('audit', 2), called({ open: { operation: { sleep: { duration: '1h' } } } }, 3)],
        [open('mail', 4, 1), open('charge', 5, 1)],
        [called({ record: { result: { id: 9_007_199_254_740_993n, paid: paid.toISOString() } } }, 5)],
        [called({ record: { result: null } }, 4), called({ record: { result: null } }, 2)],
        [...[5, 4, 2].map((request) => ended(request)), called({ record: { result: [null, null] } })],
        [ended(), ended(3), COMPLETED],
    ].map((turn) => new Set<unknown>(turn)));
});

await test('a step that fails leaves the one beside it time to be recorded', TIMEOUT, async (context) => {
    context.mock.method(console, 'error', () => null);
    const { answers } = await runWorker(context, workflow(
        { engine: [], worker: [null, null] },
        { engine: [opened('charge'), opened('mail', 2)], worker: [null, null] },
        { engine: [answered({ recorded: null }, 2)], worker: [null, null] },
    ), async ({ step }) => {
        await Promise.all([step('charge', fail), step('mail', () => setImmediate())]);
    });
    assert.deepEqual(answers.slice(2), [
        [ended(1, { reason: contract.failure }), called({ record: { result: null } }, 2)],
        [ended(2), { complete: { delivery: 'a1', outcome: outcomes.failed } }],
    ]);
});

await test('a caught step failure reaches the engine before the handler completes', TIMEOUT, async (context) => {
    const { answers } = await runWorker(context, workflow({ engine: [], worker: [null] }, { engine: [opened('charge')], worker: [null, null] }), async ({ step }) => {
        await step('charge', fail).catch(() => null);
    });
    assert.deepEqual(answers.at(-1), [ended(1, { reason: contract.failure }), COMPLETED]);
});

await test('a suspended handler lets go of what it holds, and a step in its catch runs no effect', TIMEOUT, async (context) => {
    const reached: unknown[] = [];
    await runWorker(context, workflow({ engine: [], worker: [null] }, { engine: [{ revoke: { delivery: 'a1', reason: 'suspended' } }], worker: [] }), async (job) => {
        try {
            await job.sleep('1h');
        } catch (error) {
            reached.push(error);
            await job.step('refund', () => reached.push('refunded'));
        } finally {
            reached.push('released');
        }
    });
    assert.deepEqual(reached, ['suspended', 'released']);
});

// --- [STREAMS]

await test('a new group resumes at the exact delivered position and the job log omits headers and payload', TIMEOUT, async (context) => {
    const { role: _role, ...stream } = { ...queue, app: 'media' };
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
    const reply = (...statement: unknown[]) => {
        statements.push(statement);
        return String(statement[0]).includes('jobs.signal') ? 2 : 'a1';
    };
    const transactions = [
        { unsafe: (...statement: unknown[]) => Promise.resolve([{ Id: reply(...statement) }]) },
        { query: (...statement: unknown[]) => Promise.resolve({ rows: [{ id: reply(...statement) }] }) },
    ];
    await Promise.all(transactions.map(async (transaction) => {
        const sent = await send(transaction, { ...queue, role: 'sender' }, { order: 9_007_199_254_740_993n }, { key: 'order', delay: '0s', headers: { tenant: 'acme' }, keyRetention: '7d' });
        assert.deepEqual([sent, await signal(transaction, queue, 'approved')], [{ id: 'a1' }, 2]);
    }));
    const [sending, signalling] = [['uploads', '{"order":9007199254740993}', 'order', '0s', '{"tenant":"acme"}', '7d'], ['uploads', 'approved', 'null']];
    assert.deepEqual(Map.groupBy(statements, ([text]) => text).values().map((given) => given.map(([, parameters]) => parameters)).toArray(), [[sending, sending], [signalling, signalling]]);
});

// --- [PAYLOADS]

await Promise.all(TABLES.map(({ name, schema, admitted, refused }) => test(`a send holds a payload to ${name}`, TIMEOUT, async (context) => {
    const query = context.mock.fn(() => Promise.resolve({ rows: [{ id: 'a1' }] }));
    const sent = (payload: unknown) =>
        send({ query }, { ...queue, role: 'sender', message: schema }, payload as Payload).then(() => null, (error: unknown) => (error instanceof TypeError ? error.message : error));
    assert.deepEqual(await Promise.all(refused.map(({ payload }) => sent(payload))), refused.map(({ path, reason }) => `Cannot send to ${queue.name}: payload${path}: ${reason}`));
    assert.equal(query.mock.callCount(), 0);
    assert.deepEqual(await Promise.all(admitted.map((payload) => sent(payload))), admitted.map(() => null));
})));

await test('a payload is compared as it is written, and a worker states the schema of its queue', TIMEOUT, async (context) => {
    const message = { type: 'object', properties: { at: { type: 'string' }, id: { enum: [9_007_199_254_740_993n] } }, required: ['at'] };
    const query = context.mock.fn(() => Promise.resolve({ rows: [{ id: 'a1' }] }));
    const sender = { ...queue, role: 'sender', message } as const;
    await send({ query }, sender, { at: new Date(0), id: 9_007_199_254_740_993n });
    await assert.rejects(send({ query }, sender, { at: undefined }), TypeError);
    await assert.rejects(send({ query }, sender, { at: '', id: 9_007_199_254_740_992n }), TypeError);
    assert.equal(query.mock.callCount(), 1);
    const { failure, answers } = await runWorker(context, { turns: [SHUTDOWN] }, () => {}, message);
    assert.ifError(failure);
    assert.deepEqual(answers, [[{ protocol, ...contract.opening, worker: { ...contract.opening.worker, message } }]]);
});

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
