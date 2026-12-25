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

const exact = (_key: string, value: unknown, { source = '' }): unknown =>
    typeof value === 'number' && !Number.isSafeInteger(value) && /^-?\d+$/u.test(source) ? BigInt(source) : value;

async function* received(output: Readable): AsyncGenerator<unknown, void> {
    let partial = '';
    for await (const chunk of output.setEncoding('utf8')) {
        const lines = String(chunk).split('\n');
        lines[0] = partial + lines[0];
        partial = lines.pop() ?? '';
        yield* lines.values().map((line): unknown => JSON.parse(line, exact));
    }
}

export const exchange = <Message>(engine: Engine, command: 'hold' | 'work'): Exchange<Message> => {
    const child = engine.start(['internal', command], { stdio: ['pipe', 'pipe', 'inherit'] });
    const closed = once(child, 'close').then(() => child.signalCode ?? (child.exitCode === 0 ? undefined : `status ${child.exitCode}`));
    closed.catch(() => {});
    child.stdin.on('error', () => {});
    return {
        child,
        closed,
        messages: received(child.stdout) as AsyncIterable<Message>,
        send: (message) => { if (child.stdin.writable) child.stdin.write(`${JSON.stringify(message)}\n`); },
    };
};
