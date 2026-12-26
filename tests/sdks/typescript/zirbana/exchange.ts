import { copyFile, mkdtempDisposable, readFile, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import type { TestContext } from 'node:test';
import { Engine } from 'zirbana/engine';
import { work, type Handler, type Job } from 'zirbana/jobs';
import contract from '../../jobs.json' with { type: 'json' };

// --- [FIXTURES] ------------------------------------------------------------------------

export interface Exchange {
    readonly turns: readonly { readonly engine: readonly unknown[]; readonly raw?: string | undefined; readonly worker: readonly unknown[] }[];
    readonly close?: readonly number[] | undefined;
    readonly status?: number | null | undefined;
}

const { opening: { source: { pool_url: poolUrl, ...source }, slots, worker: options } } = contract;
const FAILURE = { retry: { delay: null, reason: contract.failure } } as const;
export const outcomes = { ...contract.outcomes, failed: FAILURE, refused: FAILURE } as const;
export const queue = { ...source, poolUrl, store: 'postgres', role: 'receiver' } as const;
export const SHUTDOWN = { engine: ['shutdown'], worker: [] };

const parseReply = (line: string): unknown => JSON.parse(line, (_key, value: unknown, { source: text = '' }) =>
    (typeof value === 'number' && !Number.isSafeInteger(value) ? BigInt(text) : value));

export const scriptEngine = async (context: TestContext, exchange: Exchange) => {
    const { path, remove } = await mkdtempDisposable(`${tmpdir()}/jobs-`);
    context.after(remove);
    await Promise.all([copyFile(new URL('../../engine.js', import.meta.url), `${path}/internal`), writeFile(`${path}/work.json`, JSON.stringify(exchange))]);
    const answers = async () => (await readFile(`${path}/answers`, 'utf8')).trimEnd().split('\n').map((line) => parseReply(line)) as (readonly unknown[])[];
    return { path, answers };
};

export const runWorker = async (context: TestContext, exchange: Exchange, handler: (job: Job, signal: AbortSignal, app: { readonly stop: AbortController; readonly closed: Promise<unknown> }) => ReturnType<Handler>) => {
    const { path, answers } = await scriptEngine(context, exchange);
    const engine = new Engine({ directory: path, executable: process.execPath });
    const start = context.mock.method(engine, 'start');
    const stop = new AbortController();
    const { promise: closed, resolve } = Promise.withResolvers<unknown>();
    const working = work(queue, (job, over) => handler(job, over, { stop, closed }), { ...options, slots, engine, signal: stop.signal });
    start.mock.calls[0]?.result?.once('close', resolve);
    const failure = await working.then(() => null, (error: unknown) => error);
    return { failure, answers: await answers() };
};

export const delivery = (payload: string, attempt = 1, headers = '{}') =>
    Buffer.from(`{"work":{"id":"a","delivery":"a${attempt}","attempt":${attempt},"enqueued":"2026-12-24T08:00:01Z","headers":${headers},"payload":${payload}}}\n`);

export const replied = (kind: 'recorded' | 'failed', line: object) => ({ [kind]: { delivery: 'a1', request: 1, ...line } });

export const asked = (kind: 'step' | 'sleep', name: string, line: object = {}) => ({ ask: { delivery: 'a1', request: 1, operation: { kind, name }, ...line } });

export const workflow = (first: Exchange['turns'][number], ...rest: Exchange['turns']): Exchange =>
    ({ turns: [{ ...first, raw: delivery('null').toString('latin1') }, ...rest, SHUTDOWN] });
