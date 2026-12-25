#!/usr/bin/env node
import assert from 'node:assert/strict';
import { closeSync, readFileSync } from 'node:fs';
import process from 'node:process';
import { createInterface } from 'node:readline';
import { promisify } from 'node:util';
import contract from './jobs.json' with { type: 'json' };

// --- [VALUES] --------------------------------------------------------------------------

/** @typedef {{ readonly engine?: readonly unknown[], readonly raw?: string, readonly worker?: readonly unknown[] }} Turn */
/** @type {{ readonly jobs?: Record<string, unknown>, readonly turns: readonly Turn[], readonly deaf?: boolean, readonly status?: number | null }} */
const { jobs = {}, turns, deaf = false, status = 0 } = JSON.parse(readFileSync('exchange.json', 'utf8'));

// --- [OPERATIONS] ----------------------------------------------------------------------

const requests = createInterface({ input: process.stdin })[Symbol.asyncIterator]();

/** @type {(bytes: Buffer) => Promise<void>} */
const write = promisify(process.stdout.write.bind(process.stdout));

/** @type {(line: any, fields: (delivery: string, verb: string) => object) => unknown} */
const spelled = (line, fields) => typeof line === 'string'
    ? line
    : Object.fromEntries(Object.entries(line).map(([verb, { of, ...stated }]) => [verb, { ...fields(of, verb), ...stated }]));

/** @type {(delivery: string, verb: string) => object} */
const handed = (delivery, verb) => ({
    id: delivery.slice(0, 1),
    delivery,
    attempt: Number(delivery.slice(1)),
    ...verb === 'work' && { enqueued: '2026-12-24T08:00:01Z', headers: {}, payload: jobs[delivery.slice(0, 1)] ?? null },
});

/** @type {(expected: readonly unknown[]) => Promise<void>} */
const hear = async (expected) => {
    const heard = await Array.fromAsync(expected, () => requests.next());
    assert.deepEqual(new Set(heard.map(({ value }) => JSON.parse(value ?? 'null'))), new Set(expected));
};

// --- [ENTRY_POINTS] --------------------------------------------------------------------

setTimeout(() => { process.exit(70); }, 8000);
await hear([contract.opening]);
if (deaf) closeSync(0);
for await (const { engine = [], raw = '', worker = [] } of turns) {
    const lines = engine.map((line) => `${JSON.stringify(spelled(line, handed))}\n`).join('');
    await write(Buffer.concat([Buffer.from(lines), Buffer.from(raw, 'latin1')]));
    await hear(worker.map((line) => spelled(line, (delivery) => ({ id: delivery.slice(0, 1), delivery }))));
}
if (status !== null) process.exit(status);
