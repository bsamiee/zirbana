import { appendFileSync, closeSync, readFileSync } from 'node:fs';
import process from 'node:process';
import { createInterface } from 'node:readline';
import { promisify } from 'node:util';

// --- [OPERATIONS] ----------------------------------------------------------------------

const requests = createInterface({ input: process.stdin })[Symbol.asyncIterator]();

/** @type {(bytes: Buffer) => Promise<void>} */
const write = promisify(process.stdout.write.bind(process.stdout));

const record = (/** @type {unknown} */ answers) => { appendFileSync('answers', `${JSON.stringify(answers)}\n`); };

/** @type {(key: string, value: unknown, context: { source?: string }) => unknown} */
const exact = (_key, value, { source = '' }) => (typeof value === 'number' ? JSON.rawJSON(source) : value);

/** @type {(count: number) => Promise<unknown[]>} */
const read = async (count) => {
    const { done, value } = count === 0 ? { done: true, value: '' } : await requests.next();
    return done === true ? [] : [JSON.parse(value, exact), ...await read(count - 1)];
};

// --- [ENTRY_POINTS] --------------------------------------------------------------------

const { turns, deaf, status = 0 } = JSON.parse(readFileSync(process.argv[2] ?? '', 'utf8'));
setTimeout(() => {
    record('still running');
    process.exit(70);
}, 8000);
record(await read(1));
if (deaf) closeSync(0);
for await (const { engine, raw = '', worker } of turns) {
    const lines = engine.map((/** @type {unknown} */ line) => `${JSON.stringify(line)}\n`).join('');
    await write(Buffer.concat([Buffer.from(lines), Buffer.from(raw, 'latin1')]));
    if (worker.length > 0) record(await read(worker.length));
}
if (status !== null) process.exit(status);
