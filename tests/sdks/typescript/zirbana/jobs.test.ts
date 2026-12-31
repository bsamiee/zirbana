import assert from 'node:assert/strict';
import { once } from 'node:events';
import { test } from 'node:test';
import { setImmediate } from 'node:timers/promises';
import { inspect } from 'node:util';
import type { Sql } from 'postgres';
import { postgres } from 'zirbana';
import type { MessageSchema, Payload } from 'zirbana/connections';
import { Engine } from 'zirbana/engine';
import { CommitUnknownError, type EffectOutcome, EffectUnknownError, type Handler, type Job, type Outcome, type Schedule, send, subscribe, type SuspendingOperation, work } from 'zirbana/jobs';
import { fixture } from 'zirbana/testing';
import { PROTOCOL } from '../../../../sdks/typescript/zirbana/protocol.ts';
import contract from '../../jobs.json' with { type: 'json' };
import messages from '../../messages.json' with { type: 'json' };
import { answered, delivery, type Exchange, opened, options, queue, runWorker, scriptEngine, SHUTDOWN, workflow } from './exchange.ts';
import { currentTrace, installTracing } from './tracing.ts';

// --- [TYPES] ---------------------------------------------------------------------------

interface Observations {
    readonly reasons: unknown[];
    readonly effects: string[];
    readonly results: unknown[];
    readonly caught: unknown[];
}

interface Scenario extends Exchange, Partial<Readonly<Record<keyof Observations, readonly unknown[]>>> {
    readonly name: string;
    readonly fails?: boolean | undefined;
    readonly group?: { readonly name: string; readonly from: { readonly at: number } } | undefined;
    readonly schedules?: readonly Schedule[] | undefined;
}

interface Table {
    readonly name: string;
    readonly is_exact?: boolean | undefined;
    readonly schema: MessageSchema;
    readonly admitted: readonly unknown[];
    readonly refused: readonly { readonly payload: unknown; readonly path: string; readonly field?: string | undefined }[];
}

type Pause = { readonly sleep: string } | { readonly wait: string; readonly timeout: string };

type Instruction =
    | 'stop' | 'fail' | 'hold' | 'absorb' | 'describe' | 'trace'
    | Pause
    | { readonly together: readonly Instruction[] }
    | { readonly try: readonly Instruction[] }
    | { readonly step: string; readonly returns?: unknown; readonly fails?: boolean; readonly asks?: readonly Instruction[] }
    | { readonly effect: string; readonly asks?: readonly Instruction[]; readonly lookup?: EffectOutcome<unknown> | 'absent' | 'fails'; readonly dispatch?: EffectOutcome<unknown> }
    | { readonly commit: string; readonly returns?: unknown; readonly fails?: string | null; readonly refuses?: string }
    | { readonly answers: Outcome };

// --- [VALUES] --------------------------------------------------------------------------

const TIMEOUT = { timeout: 20_000 };
const SCENARIOS = contract.scenarios as readonly Scenario[];
const TABLES = (messages as readonly Table[]).filter((table) => table.is_exact !== true);
const { role: _role, ...source } = queue;
const { opening } = contract;
const REFUSED = { refused: { delivery: 'a1', request: 2, reason: contract.failure } };
const RETRIED = [{ end: { request: 2, failure: { reason: contract.failure } } }, { complete: { outcome: { retry: { reason: contract.failure } } } }];
const { origin, replica } = opening.worker;

// --- [OPERATIONS] ----------------------------------------------------------------------

const fail = (): never => { throw new RangeError(contract.failure); };

const refusal = (code: string): Error => Object.assign(new Error(contract.failure), { code });

const isPause = (word: Instruction): word is Pause => typeof word === 'object' && ('sleep' in word || 'wait' in word);

const play = (observed: Observations, stop: AbortController): Handler => {
    const note = (error: unknown): void => {
        if (error instanceof EffectUnknownError) observed.caught.push({ effect: error.key, receipt: error.receipt });
        else if (error instanceof CommitUnknownError) observed.caught.push({ job: error.job, delivery: error.delivery });
        else if (Error.isError(error) && 'code' in error) observed.caught.push({ state: error.code });
    };
    return async function* handle(job, over) {
        const ask = async (name: string, words: readonly Instruction[] = []): Promise<void> => {
            observed.effects.push(name);
            await Array.fromAsync(words, (word) => act(word));
        };
        const commit = async (word: Extract<Instruction, { readonly commit: string }>): Promise<void> => {
            const connection = {
                query: (text: string) => (text.includes('jobs.complete') && word.refuses !== undefined
                    ? Promise.reject(new Error(contract.failure, { cause: refusal(word.refuses) }))
                    : Promise.resolve({ rows: [{ applied: true }] })),
            };
            const begin = async (update: (transaction: typeof connection) => Promise<void>): Promise<void> => {
                await update(connection);
                if (word.fails !== undefined) throw refusal(word.fails ?? 'EPIPE');
            };
            const write = async (): Promise<unknown> => {
                await ask(word.commit);
                return word.returns;
            };
            if (word.commit === 'completion') await job.completeInTransaction(begin, write);
            else observed.results.push(await job.stepInTransaction(word.commit, begin, write));
        };
        const supply = async <Reply>(call: string, reply: Reply | 'fails' | undefined, words: readonly Instruction[] | undefined, ...reserved: readonly (string | undefined)[]): Promise<Reply> => {
            await ask([call, ...reserved].filter((part) => part !== undefined).join(' '), words);
            return reply === undefined || reply === 'fails' ? fail() : reply;
        };
        const act = async (word: Instruction): Promise<Outcome | undefined> => {
            if (word === 'stop') stop.abort();
            else if (word === 'fail') fail();
            else if (word === 'describe') observed.results.push({ id: job.id, attempt: job.attempt, position: job.position ?? null, deadline: job.deadline?.toISOString() ?? null, headers: job.headers });
            else if (word === 'trace') observed.results.push(currentTrace());
            else if (typeof word === 'string') {
                if (!over.aborted) await once(over, 'abort');
                await setImmediate();
                observed.reasons.push(over.reason);
                if (word === 'hold') over.throwIfAborted();
            } else if ('step' in word) {
                observed.results.push(await job.step(word.step, async () => {
                    await ask(word.step, word.asks);
                    return word.fails === true ? fail() : word.returns;
                }));
            } else if ('effect' in word) {
                observed.results.push(await job.stepExternal(
                    word.effect,
                    (key, receipt) => supply<EffectOutcome<unknown> | 'absent'>('lookup', word.lookup, word.asks, key, receipt),
                    (key) => supply<EffectOutcome<unknown>>('dispatch', word.dispatch, word.asks, key),
                ));
            } else if ('commit' in word) await commit(word);
            else if ('answers' in word) return word.answers;
            else throw new TypeError(`An effect cannot ${inspect(word)}`);
            return undefined;
        };
        function* pause(word: Pause): Generator<SuspendingOperation, void, unknown> {
            try {
                if ('sleep' in word) yield* job.sleep(word.sleep);
                else observed.results.push(yield* job.wait(word.wait, { timeout: word.timeout }));
            } finally {
                if (over.aborted) observed.reasons.push(over.reason);
            }
        }
        async function* follow(word: Instruction): AsyncGenerator<SuspendingOperation, Outcome | undefined, unknown> {
            if (isPause(word)) yield* pause(word);
            else if (typeof word === 'object' && 'together' in word) {
                const running = Promise.all(word.together.filter((each) => !isPause(each)).map((each) => act(each)));
                for (const each of word.together.filter((candidate) => isPause(candidate))) yield* pause(each);
                await running;
            } else if (typeof word === 'object' && 'try' in word) {
                try {
                    for (const each of word.try) yield* follow(each);
                } catch (error) {
                    note(error);
                }
            } else return act(word);
            return undefined;
        }
        let outcome: Outcome | undefined;
        for (const word of (job.payload as readonly (readonly Instruction[])[])[job.attempt - 1] ?? []) outcome = yield* follow(word);
        return outcome;
    };
};

const stated = (answers: unknown): unknown => JSON.parse(JSON.stringify(answers), (key, value: unknown) =>
    (key === 'reason' && typeof value === 'string' ? contract.reasons.find((fact) => value.includes(fact)) ?? value : value));

const place = (error: unknown): unknown => (error instanceof TypeError ? error.message.split(': ', 2)[1] : error);

// --- [TESTS] ---------------------------------------------------------------------------

installTracing();
Object.assign(process.env, { ZIRBANA_PROCESS: origin.process, ZIRBANA_RELEASE: origin.release, ZIRBANA_REPLICA: replica });

// --- [CONTRACT]

await Promise.all(SCENARIOS.map(({ name, group, schedules, reasons = [], effects = [], results = [], caught = [], fails = false, ...exchange }) => test(name, TIMEOUT, async (context) => {
    const report = context.mock.method(console, 'error', () => null);
    const { answers, engine } = await scriptEngine(context, exchange);
    const [observed, stop]: [Observations, AbortController] = [{ reasons: [], effects: [], results: [], caught: [] }, new AbortController()];
    const receiver = { ...queue, message: opening.worker.message as MessageSchema };
    const [app = '', reader = ''] = group?.name.split('/') ?? [];
    const working = group === undefined
        ? work(receiver, play(observed, stop), { ...options, engine, schedules, signal: stop.signal })
        : subscribe({ ...source, message: receiver.message, app }, reader, play(observed, stop), { ...options, engine, from: group.from.at, signal: stop.signal });
    const failure = await working.then(() => null, (error: unknown) => error);

    const sent = exchange.turns.map(({ worker }) => worker).filter((worker) => worker.length > 0);
    const expected = { protocol: PROTOCOL, ...opening, source: { ...opening.source, ...group && { group } }, worker: { ...opening.worker, ...schedules && { schedules } } };
    assert.deepEqual(stated(await answers()), [[expected], ...sent]);
    assert.deepEqual({ ...observed, fails: failure !== null }, { reasons, effects, results, caught, fails }, inspect(failure));
    assert.equal(report.mock.callCount(), JSON.stringify(sent).split('"outcome":{"retry":{"reason"').length - 1, 'failures the program is told');
})));

// --- [TRANSACTIONS]

await test('a transaction that its driver repeats after a rollback charges once', TIMEOUT, async (context) => {
    const [charges, failures]: [string[], unknown[]] = [[], []];
    const rollback = new Error('Serialization failure');
    const connection = { query: () => Promise.resolve({ rows: [{}] }) };
    const begin = (update: (transaction: typeof connection) => Promise<void>) => update(connection).catch(() => update(connection));
    const { failure, answers } = await runWorker(context, workflow(
        [null],
        { engine: [opened('reserve')], worker: [null] },
        { engine: [opened('charge', 2)], worker: [null] },
        { engine: [opened('charge', 2)], worker: [null] },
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
    assert.deepEqual([charges, failures.map((error) => Error.isError(error) && error.cause === rollback)], [['charge'], [true]]);
    assert.deepEqual(answers.at(-1)?.at(-1), { complete: { delivery: 'a1', outcome: { retry: {} } } });
});

await test('the transaction of Postgres.js reaches a handler with its own type', TIMEOUT, async (context) => {
    const statements: string[] = [];
    const transaction = Object.assign((text: TemplateStringsArray) => {
        statements.push(text.join('?'));
        return Promise.resolve([]);
    }, { unsafe: () => Promise.resolve([{ applied: true }]) });
    const sql = { begin: (effect: (given: typeof transaction) => Promise<void>) => effect(transaction) } as unknown as Sql;
    const { failure } = await runWorker(context, workflow([null], { engine: [opened('completion')], worker: [null, null] }), (job) =>
        job.completeInTransaction(sql.begin, (given) => given`UPDATE orders SET receipt = ${job.id}`));
    assert.ifError(failure);
    assert.deepEqual(statements, ['UPDATE orders SET receipt = ?']);
});

await Promise.all([
    { phase: 'waiting for a connection', isStarted: false },
    { phase: 'opening the job', isStarted: true },
].map(({ phase, isStarted }) => test(`a transaction given up while ${phase} writes nothing after its job ended`, TIMEOUT, async (context) => {
    const connection = Promise.withResolvers<{ rows: { applied: boolean }[] }>();
    const transaction = { query: () => connection.promise };
    const lost = new Error('Connection lost');
    const late = Promise.withResolvers<() => Promise<void>>();
    const writes: string[] = [];
    const { failure } = await runWorker(context, workflow([null], { engine: [opened('completion')], worker: [null, null] }), async (job) => {
        await job.completeInTransaction((write) => {
            const pending = isStarted ? write(transaction) : undefined;
            late.resolve(() => pending ?? write(transaction));
            return Promise.reject(lost);
        }, () => { writes.push(job.id); }).catch(() => null);
    });
    assert.ifError(failure);
    const write = await late.promise;
    connection.resolve({ rows: [{ applied: true }] });
    await assert.rejects(write(), (error: unknown) => error === lost);
    assert.deepEqual(writes, []);
})));

// --- [VALUES]

await test('a step whose handler does not wait for it is recorded to the last digit before the job ends', TIMEOUT, async (context) => {
    const paid = new Date(0);
    const { answers } = await runWorker(context, workflow(
        [null],
        { engine: [opened('charge')], worker: [null] },
        { engine: [answered({ recorded: null })], worker: [null, null] },
    ), ({ step }) => { void step('charge', () => ({ id: 9_007_199_254_740_993n, paid })); });
    assert.partialDeepStrictEqual(answers.slice(2), [
        [{ call: { action: { record: { result: { id: 9_007_199_254_740_993n, paid: paid.toISOString() } } } } }],
        [{ end: { request: 1 } }, { complete: { outcome: 'completed' } }],
    ]);
});

await test('a step gives back what JSON made of its result, and its type says so', TIMEOUT, async (context) => {
    const recorded = { at: '1970-01-01T00:00:00.000Z', count: 7, seen: {}, tags: ['a', null] };
    const { failure, answers } = await runWorker(context, workflow(
        [null],
        { engine: [opened('quote')], worker: [null] },
        { engine: [answered({ recorded })], worker: [null, null] },
    ), async ({ step }) => {
        const quote = await step('quote', () => ({ at: new Date(0), count: 7n, seen: new Map([['a', 1]]), tags: ['a', undefined], cancel: () => null }));
        const typed: { readonly at: string; readonly count: bigint | number; readonly tags: readonly (string | null)[] } = quote;
        assert.deepEqual(typed, recorded);
        // @ts-expect-error a map has no entries left
        assert.equal(quote.seen.size, undefined);
        // @ts-expect-error a function is not recorded
        assert.equal(quote.cancel, undefined);
    });
    assert.ifError(failure);
    assert.partialDeepStrictEqual(answers.slice(2), [[{ call: { action: { record: { result: recorded } } } }], [{ end: { request: 1 } }, { complete: { outcome: 'completed' } }]]);
});

await test('a number reaches its handler exactly', TIMEOUT, async (context) => {
    const huge = 10n ** 310n;
    const payload = `[9007199254740993,{"ids":[9007199254740992,-9007199254740993,${huge}],"quoted":"9007199254740993"},9007199254740991,-0,0.25,1e20,9007199254740992.0]`;
    const observed: unknown[] = [];
    await runWorker(context, { turns: [{ engine: [], raw: delivery(payload), worker: [null] }, SHUTDOWN] }, (job) => { observed.push(job.payload); });
    assert.deepEqual(observed, [[
        9_007_199_254_740_993n, { ids: [9_007_199_254_740_992n, -9_007_199_254_740_993n, huge], quoted: '9007199254740993' },
        Number.MAX_SAFE_INTEGER, -0, 0.25, 1e20, 2 ** 53,
    ]]);
});

await test('a stream resumes behind a record whose position no number holds, and a job prints without its content', TIMEOUT, async (context) => {
    const position = 9_007_199_254_740_993n;
    const stream = { ...source, app: 'media' };
    await assert.rejects(subscribe(stream, 'copies', fail, { engine: new Engine({ executable: '/absent' }), from: Number(position) }), RangeError);
    const raw = `{"work":{"id":"a","delivery":"a1","attempt":1,"enqueued":"2026-12-24T08:00:01Z","position":${position},"headers":{"token":"hush"},"payload":{"card":"hush"}}}\n`;
    const first = await scriptEngine(context, { turns: [{ engine: [], raw, worker: [null] }, SHUTDOWN] });
    const jobs: Job[] = [];
    await subscribe(stream, 'copies', (job) => { jobs.push(job); }, { engine: first.engine });
    const second = await scriptEngine(context, { turns: [SHUTDOWN] });
    await subscribe(stream, 'copies', fail, { engine: second.engine, from: jobs[0]?.position });
    assert.partialDeepStrictEqual((await second.answers())[0], [{ source: { group: { name: 'media/copies', from: { at: position } } } }]);
    assert.doesNotMatch(`${JSON.stringify(jobs)}${inspect(jobs)}`, /hush/u);
});

// --- [MESSAGES]

await Promise.all(TABLES.map(({ name, schema, admitted, refused }) => test(`a send refuses what no worker would take: ${name}`, TIMEOUT, async (context) => {
    const query = context.mock.fn(() => Promise.resolve({ rows: [{ id: 'a1' }] }));
    const refuse = (payload: unknown): Promise<unknown> => send({ query }, { ...queue, role: 'sender', message: schema }, payload as Payload).then(() => null, place);
    const places = await Promise.all(refused.map(({ payload }) => refuse(payload)));
    const allowed: readonly (readonly unknown[])[] = refused.map(({ path, field }) => [`payload${path}`, `payload${path}/${field}`]);
    assert.deepEqual(places.filter((found, index) => allowed[index]?.includes(found) !== true), []);
    assert.equal(query.mock.callCount(), 0);
    assert.deepEqual(await Promise.all(admitted.map((payload) => refuse(payload))), admitted.map(() => null));
})));

await test('a payload is compared as it is written, and a schema keeps its integers on both sides of a queue', TIMEOUT, async (context) => {
    const message = { type: 'object', properties: { at: { type: 'string' }, card: { const: '4111' }, id: { maximum: 9_007_199_254_740_993n } }, required: ['at'] };
    const query = context.mock.fn(() => Promise.resolve({ rows: [{ id: 'a1' }] }));
    const sender = { ...queue, role: 'sender', message } as const;
    await send({ query }, sender, { at: new Date(0), id: 9_007_199_254_740_993n });
    await assert.rejects(send({ query }, sender, { at: undefined }), TypeError);
    await assert.rejects(send({ query }, sender, { at: '', id: 9_007_199_254_740_999n }), TypeError);
    await assert.rejects(send({ query }, sender, { at: '', card: '4242' }), (error: unknown) => error instanceof TypeError && !error.message.includes('4242'));
    assert.equal(query.mock.callCount(), 1);
    const { answers, engine } = await scriptEngine(context, { turns: [SHUTDOWN] });
    await work({ ...queue, message }, fail, { engine });
    assert.partialDeepStrictEqual((await answers())[0], [{ worker: { message } }]);
});

await test('a send takes 127 levels of nesting, as a worker does, and refuses one more', TIMEOUT, async (context) => {
    const query = context.mock.fn(() => Promise.resolve({ rows: [{ id: 'a1' }] }));
    const nest = (levels: number): readonly unknown[] => JSON.parse('['.repeat(levels) + ']'.repeat(levels)) as readonly unknown[];
    const sender = { ...queue, role: 'sender', message: { type: 'array' } } as const;
    await send({ query }, sender, nest(127));
    await assert.rejects(send({ query }, sender, nest(128)), TypeError);
    assert.equal(query.mock.callCount(), 1);
});

// --- [PAUSES]

await test('a pause that its handler drops fails the attempt before anything behind it runs', TIMEOUT, async (context) => {
    context.mock.method(console, 'error', () => null);
    const effects: string[] = [];
    const { answers } = await runWorker(context, workflow([null]), async (job) => {
        // @ts-expect-error a pause ends a handler, which `await` cannot do
        // oxlint-disable-next-line typescript/await-thenable
        await job.sleep('1h');
        await job.step('mail', () => { effects.push('mail'); });
    });
    const [settled] = answers.at(-1) as readonly [{ readonly complete: { readonly outcome: { readonly retry: { readonly reason: string } } } }];
    assert.match(settled.complete.outcome.retry.reason, /yield\*/u);
    assert.deepEqual(effects, []);
});

await test('a job that is suspended lets go of what its handler holds, and a step still running at its pause is recorded first', TIMEOUT, async (context) => {
    const released: unknown[] = [];
    const { failure, answers } = await runWorker(context, workflow(
        [null, null],
        { engine: [opened('label')], worker: [null] },
        { engine: [answered({ recorded: null })], worker: [null] },
        { engine: [{ revoke: { delivery: 'a1', reason: 'suspended' } }], worker: [] },
    ), async function* (job, over) {
        using _printer = { [Symbol.dispose]: () => released.push(over.reason) };
        const printed = job.step('label', () => setImmediate());
        yield* job.sleep('1h');
        await printed;
        released.push('went on');
    });
    assert.ifError(failure);
    assert.deepEqual(released, ['suspended']);
    assert.partialDeepStrictEqual(answers.slice(1), [
        [{ call: { action: { open: { operation: { step: { name: 'label' } } } } } }, { call: { action: { open: { operation: { sleep: { duration: '1h' } } } } } }],
        [{ call: { request: 1, action: { record: { result: null } } } }],
        [{ end: { request: 1 } }],
    ]);
});

await Promise.all([
    { name: 'fails', charge: ({ step }: Job) => step('charge', fail), turns: [{ engine: [opened('charge')], worker: [null] }, { engine: [REFUSED], worker: [null, null] }], last: RETRIED },
    {
        name: 'fails inside another',
        charge: ({ step }: Job) => step('order', () => step('charge', fail)),
        turns: [{ engine: [opened('order')], worker: [null] }, { engine: [opened('charge', 3)], worker: [null, null] }, { engine: [REFUSED], worker: [null, null] }],
        last: RETRIED,
    },
    { name: 'loses its job', charge: ({ step }: Job) => step('charge', fail), turns: [{ engine: [{ revoke: { delivery: 'a1', reason: 'lost' } }], worker: [] }], last: [{ call: { request: 1 } }, { call: { request: 2 } }] },
].map(({ name, charge, turns, last }) => test(`a step that ${name} beside a pause ends its attempt and leaves the program running`, TIMEOUT, async (context) => {
    context.mock.method(console, 'error', () => null);
    const reached: string[] = [];
    const { failure, answers } = await runWorker(context, workflow([null, null], ...turns), async function* (job) {
        const charging = Promise.all([charge(job), setImmediate()]);
        yield* job.sleep('1h');
        await charging;
        reached.push(job.id);
    });
    assert.ifError(failure);
    assert.deepEqual(reached, []);
    assert.partialDeepStrictEqual(answers.at(-1), last);
})));

await test('a handler that awaits nothing else can pause in a plain generator', TIMEOUT, async (context) => {
    const passed: string[] = [];
    const { answers } = await runWorker(context, workflow([null], { engine: [answered({ recorded: true })], worker: [null, null] }), function* (job) {
        yield* job.sleep('1h');
        passed.push(job.id);
    });
    assert.partialDeepStrictEqual(answers.slice(1), [[{ call: { action: { open: { operation: { sleep: { duration: '1h' } } } } } }], [{ end: { request: 1 } }, { complete: { outcome: 'completed' } }]]);
    assert.deepEqual(passed, ['a']);
});

// --- [FAILURES]

await test('an engine that is not there fails each call and leaves the program running', TIMEOUT, async () => {
    const engine = new Engine({ executable: '/absent' });
    const ended = await Promise.allSettled([work(queue, fail, { engine }), fixture(postgres(), { engine }), engine.run([]), engine.invoke('config', {})]);
    assert.deepEqual(ended.map((call) => call.status === 'rejected' && inspect(call.reason).includes('ENOENT')), ended.map(() => true));
});
