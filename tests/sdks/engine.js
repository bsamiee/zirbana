import { appendFileSync, closeSync, readFileSync, writeFileSync } from 'node:fs';
import process from 'node:process';
import { createInterface } from 'node:readline';

// --- [OPERATIONS] ----------------------------------------------------------------------

const requests = createInterface({ input: process.stdin })[Symbol.asyncIterator]();

const record = (/** @type {unknown} */ answers) => { appendFileSync('answers', `${JSON.stringify(answers)}\n`); };

/** @type {(count: number) => Promise<unknown[]>} */
const read = async (count) => {
    const { done, value } = count === 0 ? { done: true, value: '' } : await requests.next();
    return done === true ? [] : [JSON.parse(value), ...await read(count - 1)];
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
    writeFileSync(1, Buffer.concat([Buffer.from(lines), Buffer.from(raw, 'latin1')]));
    if (worker.length > 0) record(await read(worker.length));
}
if (status !== null) process.exit(status);
