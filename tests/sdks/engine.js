import { appendFileSync, closeSync, writeFileSync } from 'node:fs';
import process from 'node:process';
import { Readable } from 'node:stream';
import { json } from 'node:stream/consumers';
import { setTimeout } from 'node:timers/promises';

import work from './work.json' with { type: 'json' };

// --- [OPERATIONS] ----------------------------------------------------------------------

async function* readLines() {
    let partial = '';
    for await (const chunk of process.stdin.setEncoding('utf8')) {
        const lines = `${partial}${chunk}`.split('\n');
        partial = lines.pop() ?? '';
        yield* lines;
    }
}

const kind = async (text = 'null') => {
    const line = await json(Readable.from([text]));
    if (typeof line !== 'object' || line === null) return line;
    return 'method' in line ? line.method : Object.keys(line).join();
};

const record = async (kinds = Array.from({ length: 1 }).fill(null)) => {
    const lines = [];
    let isExpected = true;
    for await (const line of { [Symbol.asyncIterator]: () => ({ next: () => requests.next() }) }) {
        lines.push(line);
        isExpected = kinds.includes(null) || kinds.includes(await kind(line));
        if (!isExpected || lines.length === kinds.length) break;
    }
    appendFileSync('answers', `[${lines.join(',')}]\n`);
    if (!isExpected) process.exit(70);
};

const expire = (milliseconds = 15_000) =>
    setTimeout(milliseconds, '"still running"\n').then((line) => {
        appendFileSync('answers', line);
        process.exit(70);
    });

// --- [ENTRY_POINTS] --------------------------------------------------------------------

const { turns, close = [], status = 0 } = work;
const requests = readLines();
const deadline = expire();
writeFileSync('pid', String(process.pid));
await record();
close.forEach((descriptor) => {
    closeSync(descriptor);
});
await Array.fromAsync(turns, async ({ engine, worker, padding = 0, raw = '' }) => {
    const lines = engine.map((line) => `${JSON.stringify(line)}\n`).join('');
    const bytes = Buffer.concat([Buffer.alloc(padding, ' '), Buffer.from(lines), Buffer.from(raw, 'latin1')]);
    await new Promise((written) => {
        process.stdout.write(bytes, written);
    });
    if (worker.length > 0) await record(await Promise.all(worker.map((line) => kind(JSON.stringify(line)))));
});
process.exit(status ?? (await deadline));
