import { addAbortListener } from 'node:events';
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

function deliveries(handler: Parameters<typeof work>[1], write: (message: object) => void, fail: (error: unknown) => void) {
    let current: { readonly job: Job; readonly controller: AbortController; readonly settled: Promise<void> } | undefined;
    const perform = async (job: Job, signal: AbortSignal): Promise<void> => {
        let completed = true;
        try {
            if (!signal.aborted) await handler(job, signal);
        } catch (error) {
            completed = false;
            if (!signal.aborted) console.error(error);
        }
        const outcome = completed && !signal.aborted ? 'completed' : { retry: { delay: null } };
        write({ complete: { id: job.id, delivery: job.delivery, outcome } });
    };
    const dispatch = (event: DeliveryEvent): void => {
        if ('work' in event) {
            if (current !== undefined) throw new Error('The engine sent a second delivery before the first settled');
            const controller = new AbortController();
            const settled = Promise.resolve().then(() => perform(event.work, controller.signal)).catch(fail).finally(() => { current = undefined; });
            current = { job: event.work, controller, settled };
        } else if ('cancel' in event) {
            const { id, delivery, reason } = event.cancel;
            if (current?.job.id === id && current.job.delivery === delivery) current.controller.abort(reason);
        } else {
            throw new Error('The engine returned an unknown worker event');
        }
    };
    return {
        dispatch,
        abort(reason: unknown) { current?.controller.abort(reason); },
        get settled() { return current?.settled; },
    };
}

async function receive(stdout: Readable, dispatch: (event: DeliveryEvent) => void): Promise<boolean> {
    let partial = '';
    function* events(chunk: string): Generator<DeliveryEvent | 'shutdown'> {
        const frames = chunk.split('\n');
        const tail = frames.pop() ?? '';
        for (const frame of frames) {
            yield JSON.parse(partial + frame, (_key, value: unknown, { source }) =>
                typeof value === 'number' && !Number.isSafeInteger(value) && source !== undefined && !/[.eE]/u.test(source)
                    ? BigInt(source)
                    : value);
            partial = '';
        }
        partial += tail;
    }
    for await (const chunk of stdout.setEncoding('utf8')) {
        for (const event of events(String(chunk))) {
            if (event === 'shutdown') return true;
            dispatch(event);
        }
    }
    return false;
}

export async function work(
    queue: QueueReceiver,
    handler: (job: Job, signal: AbortSignal) => void | Promise<void>,
    { engine = new Engine(), signal, timeout, retry, version }: WorkOptions = {},
): Promise<void> {
    if (signal?.aborted === true) return;
    if (queue.store !== 'postgres' || !['receiver', 'private'].includes(queue.role)) throw new TypeError(`Queue ${queue.name} needs PostgreSQL receiver access`);
    const child = engine.start(['internal', 'work'], { stdio: ['pipe', 'pipe', 'inherit'] });
    const exit = Promise.withResolvers<{ readonly status: number | null; readonly signal: NodeJS.Signals | null }>();
    let closed = false;
    let shutdown = false;
    let failure: Error | undefined;
    let refusal: ErrorOptions = {};

    const fail = (cause: unknown): void => {
        if (closed) return;
        closed = true;
        failure = cause instanceof Error ? cause : new Error('The worker connection failed', { cause });
        worker.abort(failure);
        child.stdout.destroy();
        child.stdin.destroy();
        child.kill('SIGKILL');
    };
    const write = (message: object): void => {
        if (!closed) child.stdin.write(JSON.stringify(message) + '\n');
    };
    const worker = deliveries(handler, write, fail);
    child.once('close', (status, signal) => { exit.resolve({ status, signal }); });
    child.on('error', fail);
    child.stdin.on('error', (cause) => { refusal = { cause }; });
    const stop = signal === undefined ? undefined : addAbortListener(signal, () => { write({ shutdown: {} }); });
    try {
        write({ source: { queue: { store: queue.store, url: queue.url, pool_url: queue.poolUrl, name: queue.name } }, timeout, retry, version });
        shutdown = await receive(child.stdout, worker.dispatch);
    } catch (error) {
        fail(error);
    } finally {
        stop?.[Symbol.dispose]();
        closed = true;
        worker.abort(failure ?? (shutdown ? 'shutdown' : 'lost'));
        child.stdin.end();
    }

    const [result] = await Promise.all([exit.promise, worker.settled]);
    if (failure !== undefined) throw failure;
    const ended = result.status === null ? `signal ${result.signal}` : `status ${result.status}`;
    if (result.status !== 0 || !shutdown) {
        throw new Error(`The queue worker exited with ${ended}${shutdown ? '' : ' before acknowledging shutdown'}`, refusal);
    }
}
