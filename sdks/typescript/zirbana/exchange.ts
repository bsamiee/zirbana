import { once } from 'node:events';
import type { Readable } from 'node:stream';
import type { Child, Engine } from '#/engine';

// --- [TYPES] ---------------------------------------------------------------------------

export interface Exchange<Message> {
    readonly child: Child<['pipe', 'pipe', 'inherit']>;
    readonly closed: Promise<string | undefined>;
    readonly messages: AsyncIterable<Message>;
    readonly send: (message: unknown) => void;
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const decoded = (line: string) => JSON.parse(line, (_key, value: unknown, { source = '' }) =>
    typeof value === 'number' && !Number.isSafeInteger(value) && /^-?\d+$/u.test(source) ? BigInt(source) : value);

async function* received(output: Readable) {
    let partial = '';
    for await (const chunk of output.setEncoding('utf8')) {
        const lines = String(chunk).split('\n');
        lines[0] = partial + lines[0];
        partial = lines.pop() ?? '';
        yield* lines.values().map(decoded);
    }
}

export const exchange = <Message>(engine: Engine, command: 'hold' | 'work'): Exchange<Message> => {
    const child = engine.start(['internal', command], { stdio: ['pipe', 'pipe', 'inherit'] });
    const closed = once(child, 'close').then(([status, signal]) => signal ?? (status === 0 ? undefined : `status ${status}`));
    closed.catch(() => undefined);
    child.stdin.on('error', () => undefined);
    return {
        child,
        closed,
        messages: received(child.stdout),
        send: (message) => { if (child.stdin.writable) child.stdin.write(`${JSON.stringify(message)}\n`); },
    };
};
