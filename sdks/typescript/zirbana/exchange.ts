import { addAbortListener, once } from 'node:events';
import type { Readable } from 'node:stream';
import type { Engine } from '#engine';
import type { JsonValue } from '#protocol';

// --- [TYPES] ---------------------------------------------------------------------------

/** A message as its sender may state it: JSON leaves out an option that is `undefined`, and `write` refuses what JSON cannot hold. */
type Written<Message> =
    JsonValue extends Message ? unknown
    : Message extends object ? { readonly [Key in keyof Message]: Written<Message[Key]> | (object extends Pick<Message, Key> ? undefined : never) }
    : Message;

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [JSON]

const encodeNumber = (_key: string, value: unknown): unknown => {
    if (typeof value === 'number' && (!Number.isFinite(value) || Math.abs(value) > Number.MAX_SAFE_INTEGER)) {
        throw new RangeError(`JSON cannot hold ${value} exactly. State a finite number, and a bigint outside the safe integers`);
    }
    return typeof value === 'bigint' ? JSON.rawJSON(String(value)) : value;
};

const encode = (value: unknown): string => JSON.stringify(value, encodeNumber);

const decode = (text: string): unknown => JSON.parse(text, (_key, value: unknown, { source = '' }) =>
    (typeof value === 'number' && !Number.isSafeInteger(value) && /^-?\d+$/u.test(source) ? BigInt(source) : value));

// --- [LINES]

/** Lines of a stream, each with its `\n`. A last line without one comes from a writer that stopped. */
async function* readLines(chunks: AsyncIterable<string>): AsyncGenerator<string, void> {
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
    for await (const line of readLines(output.setEncoding('utf8'))) if (line.endsWith('\n')) yield decode(line);
}

// --- [ANSWERS]

/** What a promise gives, for no longer than a signal allows. The work behind it goes on, as others can wait for it too. */
const untilAborted = async <Value>(signal: AbortSignal | undefined, value: Promise<Value>): Promise<Value> => {
    const { promise, reject } = Promise.withResolvers<never>();
    using _listening = signal && addAbortListener(signal, () => { reject(signal.reason); });
    return await Promise.race([value, promise]);
};

/** Requests by number, whose answers come in any order. The end of their connection fails those that wait and all later ones, with its reason. */
const createRequests = <Answer>(ended: AbortSignal) => {
    const pending = new Map<number | null, PromiseWithResolvers<Answer>>();
    addAbortListener(ended, () => { for (const { reject } of pending.values()) reject(ended.reason); });
    return {
        ask: async (request: number, send: () => void): Promise<Answer> => {
            ended.throwIfAborted();
            const reply = Promise.withResolvers<Answer>();
            pending.set(request, reply);
            try {
                send();
                return await reply.promise;
            } finally {
                pending.delete(request);
            }
        },
        answer: (request: number, value: Answer): void => { pending.get(request)?.resolve(value); },
        /** Whether a request waited for this refusal. */
        refuse: (request: number | null, error: Error): boolean => {
            pending.get(request)?.reject(error);
            return pending.has(request);
        },
        isWaiting: (): boolean => pending.size > 0,
    };
};

// --- [ENGINE]

/** Start a command of the engine that speaks JSON lines in both directions. */
const exchange = async (engine: Engine, command: 'hold' | 'work') => {
    const child = engine.start(['internal', command], { stdio: ['pipe', 'pipe', 'inherit'] });
    await once(child, 'spawn');
    const closed = once(child, 'close').then(() => child.signalCode ?? `status ${child.exitCode}`);
    closed.catch(() => {});
    child.stdin.on('error', () => {});
    return {
        child,
        closed,
        messages: readMessages(child.stdout),
        write: (message: unknown): void => { child.stdin.write(`${encode(message)}\n`); },
    };
};

// --- [EXPORTS] -------------------------------------------------------------------------

export { createRequests, decode, encode, encodeNumber, exchange, readLines, untilAborted, type Written };
