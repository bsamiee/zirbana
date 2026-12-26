import { appendFileSync, closeSync } from 'node:fs';
import process from 'node:process';
import { createInterface } from 'node:readline';
import { setTimeout } from 'node:timers/promises';
import script from './work.json' with { type: 'json' };

// --- [OPERATIONS] ----------------------------------------------------------------------

const record = async (count = 1) => {
    const lines = await Array.fromAsync({ length: count }, async () => (await requests.next()).value);
    appendFileSync('answers', `[${lines.filter((line) => line !== undefined).join(',')}]\n`);
};

const play = async ({ turns, close = [], status = 0 } = script) => {
    await record();
    close.forEach((fd) => closeSync(fd));
    await Array.fromAsync(turns, async ({ engine, raw = '', worker }) => {
        const lines = engine.values().map((line) => `${JSON.stringify(line)}\n`).join('');
        const bytes = Buffer.concat([Buffer.from(lines), Buffer.from(raw, 'latin1')]);
        await new Promise((written) => { process.stdout.write(bytes, written); });
        return worker.length > 0 && record(worker.length);
    });
    return status ?? deadline;
};

const expire = async () => {
    await setTimeout(8000);
    appendFileSync('answers', '"still running"\n');
    return 70;
};

// --- [ENTRY_POINTS] --------------------------------------------------------------------

const requests = createInterface({ input: process.stdin })[Symbol.asyncIterator]();
const deadline = expire();
process.exit(await Promise.race([play(), deadline]));
