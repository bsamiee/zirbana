import { appendFileSync, closeSync, readFileSync } from 'node:fs';
import process from 'node:process';
import { createInterface } from 'node:readline';

// --- [OPERATIONS] ----------------------------------------------------------------------

/** @typedef {{ engine: unknown[], raw?: string, worker: unknown[] }} Turn */
/** @typedef {{ turns: Turn[], deaf?: boolean, status?: number | null }} Script */

const requests = createInterface({ input: process.stdin })[Symbol.asyncIterator]();

/** @type {(bytes: Buffer) => Promise<void>} */
const write = async (bytes) => { await new Promise((written) => { process.stdout.write(bytes, written); }); };

/** @type {(answers: unknown) => void} */
const record = (answers) => { appendFileSync('answers', `${JSON.stringify(answers)}\n`); };

/** @type {(key: string, value: unknown, context: { source?: string }) => unknown} */
const exact = (_key, value, { source = '' }) => (typeof value === 'number' ? JSON.rawJSON(source) : value);

/** @type {(count: number) => Promise<unknown[]>} */
const read = async (count) => {
    const { done, value } = count === 0 ? { done: true, value: '' } : await requests.next();
    /** @type {unknown} */
    const answer = done === true ? undefined : JSON.parse(value, exact);
    return done === true ? [] : [answer, ...await read(count - 1)];
};

// --- [ENTRY_POINTS] --------------------------------------------------------------------

/** @type {unknown} */
const told = JSON.parse(readFileSync(process.argv[2] ?? '', 'utf8'));
const { turns, deaf = false, status = 0 } =
    /** @type {Script} */
    (told);
setTimeout(() => {
    record('still running');
    process.exit(70);
}, 8000);
record(await read(1));
if (deaf) closeSync(0);
await turns.reduce(async (earlier, { engine, raw = '', worker }) => {
    await earlier;
    const lines = engine.map((line) => `${JSON.stringify(line)}\n`).join('');
    await write(Buffer.concat([Buffer.from(lines), Buffer.from(raw, 'latin1')]));
    if (worker.length > 0) record(await read(worker.length));
}, Promise.resolve());
if (status !== null) process.exit(status);
