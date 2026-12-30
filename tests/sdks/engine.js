import { appendFileSync, closeSync, writeFileSync } from 'node:fs';
import process from 'node:process';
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

const kind = (text = 'null') => {
    const line = JSON.parse(text);
    return typeof line === 'string' ? line : line && (line.method ?? Object.keys(line).join());
};

const record = async (kinds = [kind()]) => {
    const lines = [];
    let isExpected = true;
    while (isExpected && lines.length < kinds.length) {
        const { value: line } = await requests.next();
        if (line === undefined) break;
        lines.push(line);
        isExpected = kinds.includes(null) || kinds.includes(kind(line));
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
const responses = new Map(turns.filter(({ worker }) => worker.length > 0).map((turn) => [turn, record.bind(null, turn.worker.map((line) => kind(JSON.stringify(line))))]));
const deadline = expire();
writeFileSync('pid', String(process.pid));
await record();
close.forEach((descriptor) => {
    closeSync(descriptor);
});
await Array.fromAsync(turns, async (turn) => {
    const { engine, padding = 0, raw = '' } = turn;
    const lines = engine.map((line) => `${JSON.stringify(line)}\n`).join('');
    const bytes = Buffer.concat([Buffer.alloc(padding, ' '), Buffer.from(lines), Buffer.from(raw, 'latin1')]);
    await new Promise((written) => {
        process.stdout.write(bytes, written);
    });
    await responses.get(turn)?.();
});
process.exit(status ?? (await deadline));
