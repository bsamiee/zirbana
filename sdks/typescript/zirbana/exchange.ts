import { once } from 'node:events';
import type { Readable } from 'node:stream';
import type { Engine } from '#engine';

// --- [OPERATIONS] ----------------------------------------------------------------------

export const encodeNumber = (_key: string, value: unknown): unknown => {
    if (typeof value === 'number' && (!Number.isFinite(value) || Math.abs(value) > Number.MAX_SAFE_INTEGER)) {
        throw new RangeError(`JSON cannot hold ${value} exactly. State a finite number, and a bigint outside the safe integers`);
    }
    return typeof value === 'bigint' ? JSON.rawJSON(String(value)) : value;
};

export const decodeInteger = (_key: string, value: unknown, { source = '' }): unknown =>
    typeof value === 'number' && !Number.isSafeInteger(value) && /^-?\d+$/u.test(source) ? BigInt(source) : value;

export async function* readLines(chunks: AsyncIterable<string>): AsyncGenerator<string, void> {
    let partial = '';
    for await (const chunk of chunks) {
        const lines = chunk.split('\n');
        lines[0] = partial + lines[0];
        partial = lines.pop() ?? '';
        yield* lines.values().map((line) => `${line}\n`);
    }
    if (partial !== '') yield partial;
}

async function* readMessages(output: Readable): AsyncGenerator<unknown, void> {
    for await (const line of readLines(output.setEncoding('utf8'))) if (line.endsWith('\n')) yield JSON.parse(line, decodeInteger);
}

export const exchange = async (engine: Engine, command: 'hold' | 'work') => {
    const child = engine.start(['internal', command], { stdio: ['pipe', 'pipe', 'inherit'] });
    await once(child, 'spawn');
    const closed = once(child, 'close').then(() => child.signalCode ?? `status ${child.exitCode}`);
    closed.catch(() => {});
    child.stdin.on('error', () => {});
    return {
        child,
        closed,
        messages: readMessages(child.stdout),
        write: (message: unknown): void => { child.stdin.write(`${JSON.stringify(message)}\n`); },
    };
};
