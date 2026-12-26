import { appendFileSync, closeSync, writeFileSync } from 'node:fs';
import process from 'node:process';
import { createInterface } from 'node:readline';
import { setTimeout } from 'node:timers/promises';

import work from './work.json' with { type: 'json' };

// --- [OPERATIONS] ----------------------------------------------------------------------

const record = async (length = 1) => {
    const lines = await Array.fromAsync({ length }, async () => (await requests.next()).value);
    const answers = lines.filter((line) => line !== undefined).join(',');
    appendFileSync('answers', `[${answers}]\n`);
};

const expire = (milliseconds = 8_000) =>
    setTimeout(milliseconds, '"still running"\n').then((line) => {
        appendFileSync('answers', line);
        process.exit(70);
    });

// --- [ENTRY_POINTS] --------------------------------------------------------------------

const { turns, close = [], status = 0 } = work;
const requests = createInterface({ input: process.stdin })[Symbol.asyncIterator]();
const responses = new Map(turns.filter(({ worker }) => worker.length > 0).map((turn) => [turn, record.bind(null, turn.worker.length)]));
const deadline = expire();
writeFileSync('pid', String(process.pid));
await record();
close.forEach((descriptor) => {
    closeSync(descriptor);
});
await Array.fromAsync(turns, async (turn) => {
    const { engine, raw = '' } = turn;
    const lines = engine.map((line) => `${JSON.stringify(line)}\n`).join('');
    const bytes = Buffer.concat([Buffer.from(lines), Buffer.from(raw, 'latin1')]);
    await new Promise((written) => {
        process.stdout.write(bytes, written);
    });
    await responses.get(turn)?.();
});
process.exit(status ?? (await deadline));
