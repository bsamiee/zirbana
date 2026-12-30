import { copyFile, mkdtempDisposable, readFile, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import type { TestContext } from 'node:test';
import { Engine } from 'zirbana/engine';
import { work, type Handler, type WorkOptions } from 'zirbana/jobs';
import contract from '../../jobs.json' with { type: 'json' };

// --- [TYPES] ---------------------------------------------------------------------------

export interface Exchange {
    readonly turns: readonly { readonly engine: readonly unknown[]; readonly padding?: number | undefined; readonly raw?: string | undefined; readonly worker: readonly unknown[] }[];
    readonly close?: readonly number[] | undefined;
    readonly status?: number | null | undefined;
}

// --- [FIXTURES] ------------------------------------------------------------------------

const { opening: { source: { pool_url: poolUrl, ...source }, slots, worker: { message: _message, grace_period: gracePeriod, origin: _origin, ...worker } } } = contract;
export const queue = { ...source, poolUrl, store: 'postgres', tls: false, role: 'receiver' } as const;
export const options = { ...worker, slots, gracePeriod } as const;
export const SHUTDOWN = { engine: ['shutdown'], worker: [] };

export const parseReply = (line: string): unknown => JSON.parse(line, (_key, value: unknown, { source: text = '' }) =>
    (typeof value === 'number' && !Number.isSafeInteger(value) ? BigInt(text) : value));

export const scriptEngine = async (context: TestContext, exchange: Exchange) => {
    const { path, remove } = await mkdtempDisposable(`${tmpdir()}/exchange-`);
    context.after(remove);
    await Promise.all([copyFile(new URL('../../engine.js', import.meta.url), `${path}/internal`), writeFile(`${path}/work.json`, JSON.stringify(exchange))]);
    const answers = async () => (await readFile(`${path}/answers`, 'utf8')).trimEnd().split('\n').map((line) => parseReply(line)) as (readonly unknown[])[];
    return { path, answers, engine: new Engine({ directory: path, executable: process.execPath }) };
};

export const runWorker = async (context: TestContext, exchange: Exchange, handler: Handler, given: WorkOptions = {}) => {
    const { answers, engine } = await scriptEngine(context, exchange);
    const failure = await work(queue, handler, { ...options, engine, ...given }).then(() => null, (error: unknown) => error);
    return { failure, answers: await answers() };
};

export const delivery = (payload: string, headers = '{}') =>
    `{"work":{"id":"a","delivery":"a1","attempt":1,"enqueued":"2026-12-24T08:00:01Z","headers":${headers},"payload":${payload}}}\n`;

export const answered = (value: unknown, request = 1) => ({ answer: { delivery: 'a1', request, value } });

export const opened = (key: string, request = 1) => answered({ opened: { key, unknown: false } }, request);

export const workflow = (first: readonly unknown[], ...rest: Exchange['turns']): Exchange =>
    ({ turns: [{ engine: [], raw: delivery('null'), worker: first }, ...rest, SHUTDOWN] });
