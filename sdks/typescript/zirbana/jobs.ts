import { addAbortListener, once } from 'node:events';
import type { Readable } from 'node:stream';
import type { ISql } from 'postgres';
import { Engine } from '#/engine';

// --- [TYPES] ---------------------------------------------------------------------------

export interface QueueProducer {
    readonly store: string;
    readonly name: string;
    readonly url: string;
    readonly role: 'sender' | 'private';
}

export interface SendOptions {
    readonly key?: string;
    readonly delay?: string;
    readonly headers?: Readonly<Record<string, string>>;
}

export interface SendReceipt {
    readonly id: string;
}

export interface QueueReceiver {
    readonly store: string;
    readonly name: string;
    readonly url: string;
    readonly poolUrl: string;
    readonly role: 'receiver' | 'private';
}

export interface Job {
    readonly id: string;
    readonly delivery: string;
    readonly attempt: number;
    readonly enqueued: string;
    readonly headers: Readonly<Record<string, string>>;
    readonly payload: unknown;
}

export interface WorkOptions {
    readonly engine?: Engine;
    readonly signal?: AbortSignal;
    readonly slots?: number;
    readonly timeout?: string;
    readonly retry?: {
        readonly attempts?: number;
        readonly cap?: string;
        readonly initial?: string;
        readonly jitter?: boolean;
    };
    readonly version?: string;
}

type DeliveryEvent = { readonly work: Job } | {
    readonly cancel: Pick<Job, 'id' | 'delivery' | 'attempt'> & { readonly reason: 'timeout' | 'shutdown' | 'lost' };
};

// --- [OPERATIONS] ----------------------------------------------------------------------

export async function send(
    transaction: ISql,
    queue: QueueProducer,
    payload: Parameters<ISql['json']>[0] | bigint,
    { key, delay, headers = {} }: SendOptions = {},
): Promise<SendReceipt> {
    if (queue.store !== 'postgres' || !['sender', 'private'].includes(queue.role)) throw new TypeError(`Queue ${queue.name} needs PostgreSQL sender access`);
    const message = JSON.stringify(payload, (_key, value: unknown) => {
        if (typeof value === 'number' && (!Number.isFinite(value) || (Number.isInteger(value) && !Number.isSafeInteger(value)))) {
            throw new RangeError('Job numbers must be finite. Use bigint for integers outside the safe number range');
        }
        return typeof value === 'bigint' ? JSON.rawJSON(String(value)) : value;
    });
    const [receipt] = await transaction<[SendReceipt]>`
        SELECT jobs.send(
            ${queue.name},
            ${message}::text::json,
            ${key ?? null},
            ${delay ?? null}::interval,
            ${JSON.stringify(headers)}::text::jsonb
        )::text AS id
    `.transform(false);
    return receipt;
}

async function* events(stdout: Readable): AsyncGenerator<DeliveryEvent | 'shutdown'> {
    let partial = '';
    for await (const chunk of stdout.setEncoding('utf8')) {
        const frames = (partial + String(chunk)).split('\n');
        partial = frames.pop() ?? '';
        for (const frame of frames) {
            yield JSON.parse(frame, (_key, value: unknown, { source }) =>
                typeof value === 'number' && !Number.isSafeInteger(value) && source !== undefined && !/[.eE]/u.test(source)
                    ? BigInt(source)
                    : value);
        }
    }
}

export async function work(
    queue: QueueReceiver,
    handler: (job: Job, signal: AbortSignal) => void | Promise<void>,
    { engine = new Engine(), signal, slots, timeout, retry, version }: WorkOptions = {},
): Promise<void> {
    if (signal?.aborted === true) return;
    if (queue.store !== 'postgres' || !['receiver', 'private'].includes(queue.role)) throw new TypeError(`Queue ${queue.name} needs PostgreSQL receiver access`);
    const child = engine.start(['internal', 'work'], { stdio: ['pipe', 'pipe', 'inherit'] });
    const exit = once(child, 'close');
    const running = new Map<string, { readonly controller: AbortController; readonly settled: Promise<void> }>();
    let refusal: ErrorOptions = {};
    child.stdin.on('error', (cause) => { refusal = { cause }; });
    const write = (message: unknown): void => { if (child.stdin.writable) child.stdin.write(JSON.stringify(message) + '\n'); };
    const perform = async (job: Job, cancelled: AbortSignal): Promise<void> => {
        const completed = await Promise.resolve().then(() => handler(job, cancelled)).then(() => !cancelled.aborted, (error: unknown) => {
            if (!cancelled.aborted) console.error(error);
            return false;
        });
        running.delete(job.delivery);
        write({ complete: { id: job.id, delivery: job.delivery, outcome: completed ? 'completed' : { retry: { delay: null } } } });
    };

    let ended: unknown = 'lost';
    using _stop = signal === undefined ? undefined : addAbortListener(signal, () => { write('shutdown'); });
    try {
        write({ source: { queue: { url: queue.url, pool_url: queue.poolUrl, name: queue.name } }, slots, worker: { timeout, retry, version } });
        for await (const event of events(child.stdout)) {
            if (event === 'shutdown') {
                ended = event;
                break;
            }
            if ('work' in event) {
                const controller = new AbortController();
                running.set(event.work.delivery, { controller, settled: perform(event.work, controller.signal) });
            } else {
                running.get(event.cancel.delivery)?.controller.abort(event.cancel.reason);
            }
        }
    } catch (error) {
        ended = error;
        child.kill('SIGKILL');
    }
    child.stdin.end();
    const settling = [...running.values()].map(({ controller, settled }) => {
        controller.abort(ended);
        return settled;
    });
    const [[status, killed]] = await Promise.all([exit, ...settling]) as [[number | null, NodeJS.Signals | null]];
    if (ended instanceof Error) throw ended;
    if (status !== 0 || ended !== 'shutdown') {
        const cause = status === null ? `signal ${killed}` : `status ${status}`;
        throw new Error(`The queue worker exited with ${cause}${ended === 'shutdown' ? '' : ' before acknowledging shutdown'}`, refusal);
    }
}
