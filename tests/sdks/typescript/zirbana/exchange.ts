import { copyFile, mkdtempDisposable, readFile, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import type { TestContext } from 'node:test';
import type { MessageSchema } from 'zirbana/connections';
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
const FAILURE = { retry: { reason: contract.failure } } as const;
export const outcomes = { ...contract.outcomes, failed: FAILURE, refused: FAILURE, uncertain: { retry: { reason: contract.uncertain } } } as const;
export const queue = { ...source, poolUrl, store: 'postgres', tls: false, role: 'receiver' } as const;
export const SHUTDOWN = { engine: ['shutdown'], worker: [] };

export const parseReply = (line: string): unknown => JSON.parse(line, (_key, value: unknown, { source: text = '' }) =>
    (typeof value === 'number' && !Number.isSafeInteger(value) ? BigInt(text) : value));

export const scriptEngine = async (context: TestContext, exchange: Exchange) => {
    const { path, remove } = await mkdtempDisposable(`${tmpdir()}/jobs-`);
    context.after(remove);
    await Promise.all([copyFile(new URL('../../engine.js', import.meta.url), `${path}/internal`), writeFile(`${path}/work.json`, JSON.stringify(exchange))]);
    const answers = async () => (await readFile(`${path}/answers`, 'utf8')).trimEnd().split('\n').map((line) => parseReply(line)) as (readonly unknown[])[];
    return { path, answers };
};

export const runWorker = async (context: TestContext, exchange: Exchange, handler: (job: Job, signal: AbortSignal, app: { readonly stop: AbortController }) => ReturnType<Handler>, message?: MessageSchema) => {
    const { path, answers } = await scriptEngine(context, exchange);
    const engine = new Engine({ directory: path, executable: process.execPath });
    const stop = new AbortController();
    const working = work({ ...queue, ...(message === undefined ? {} : { message }) }, (job, over) => handler(job, over, { stop }), { ...options, slots, engine, signal: stop.signal });
    const failure = await working.then(() => null, (error: unknown) => error);
    return { failure, answers: await answers() };
};

export const delivery = (payload: string, attempt = 1, headers = '{}') =>
    Buffer.from(`{"work":{"id":"a","delivery":"a${attempt}","attempt":${attempt},"enqueued":"2026-12-24T08:00:01Z","headers":${headers},"payload":${payload}}}\n`);

export const answered = (value: unknown, request = 1) => ({ answer: { delivery: 'a1', request, value } });

export const opened = (key: string, request = 1, reservation: object = {}) => answered({ opened: { key, unknown: false, ...reservation } }, request);

export const called = (action: unknown, request = 1) => ({ call: { delivery: 'a1', request, action } });

export const ended = (request = 1, failure?: object) => ({ end: { delivery: 'a1', request, ...(failure === undefined ? {} : { failure }) } });

export const workflow = (first: Exchange['turns'][number], ...rest: Exchange['turns']): Exchange =>
    ({ turns: [{ ...first, raw: delivery('null').toString('latin1') }, ...rest, SHUTDOWN] });
