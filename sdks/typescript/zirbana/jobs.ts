import { addAbortListener } from 'node:events';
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

type WorkerEvent = { readonly work: Job } | {
    readonly cancel: Pick<Job, 'id' | 'delivery' | 'attempt'> & { readonly reason: 'timeout' | 'shutdown' | 'lost' };
} | 'shutdown';

// --- [OPERATIONS] ----------------------------------------------------------------------

export async function send(
    transaction: ISql,
    queue: QueueProducer,
    payload: Parameters<ISql['json']>[0],
    { key, delay, headers = {} }: SendOptions = {},
): Promise<SendReceipt> {
    if (queue.store !== 'postgres' || !['sender', 'private'].includes(queue.role)) {
        throw new TypeError(`Queue ${queue.name} needs PostgreSQL sender access`);
    }
    const [receipt] = await transaction<[SendReceipt]>`
        SELECT jobs.send(
            ${queue.name},
            ${JSON.stringify(payload)}::text::json,
            ${key ?? null},
            ${delay ?? null}::interval,
            ${transaction.json(headers)}
        )::text AS id
    `.transform(false);
    return receipt;
}

export async function work(
    queue: QueueReceiver,
    handler: (job: Job, signal: AbortSignal) => void | Promise<void>,
    { engine = new Engine(), signal, timeout, retry, version }: WorkOptions = {},
): Promise<void> {
    if (signal?.aborted) return;
    if (queue.store !== 'postgres' || !['receiver', 'private'].includes(queue.role)) {
        throw new TypeError(`Queue ${queue.name} needs PostgreSQL receiver access`);
    }
    const child = engine.start(['internal', 'work'], { stdio: ['pipe', 'pipe', 'inherit'] });
    const stdout = child.stdout.setEncoding('utf8');
    const exit = Promise.withResolvers<{ readonly status: number | null; readonly signal: NodeJS.Signals | null }>();
    let current: { readonly job: Job; readonly controller: AbortController; readonly settled: Promise<void> } | undefined;
    let closed = false;
    let shutdown = false;
    let failure: Error | undefined;
    let refusal: ErrorOptions = {};

    const fail = (cause: unknown): void => {
        if (closed) return;
        closed = true;
        failure = cause instanceof Error ? cause : new Error('The worker connection failed', { cause });
        current?.controller.abort(failure);
        stdout.destroy();
        child.stdin.destroy();
        child.kill('SIGKILL');
    };
    child.once('close', (status, signal) => exit.resolve({ status, signal }));
    child.on('error', fail);
    child.stdin.on('error', (cause) => { refusal = { cause }; });

    const write = (message: object): void => {
        if (!closed) child.stdin.write(JSON.stringify(message) + '\n');
    };
    const perform = async (job: Job, controller: AbortController): Promise<void> => {
        let completed = true;
        try {
            if (!controller.signal.aborted) await handler(job, controller.signal);
        } catch (error) {
            completed = false;
            if (!controller.signal.aborted) console.error(error);
        }
        const outcome = completed && !controller.signal.aborted ? 'completed' : { retry: { delay: null } };
        write({ complete: { id: job.id, delivery: job.delivery, outcome } });
    };

    const stop = signal === undefined ? undefined : addAbortListener(signal, () => write({ shutdown: {} }));
    try {
        write({ source: { queue: { store: queue.store, url: queue.url, pool_url: queue.poolUrl, name: queue.name } }, timeout, retry, version });
        let partial = '';
        messages: for await (const chunk of stdout) {
            const frames = String(chunk).split('\n');
            const tail = frames.pop() ?? '';
            for (const frame of frames) {
                const event: WorkerEvent = JSON.parse(partial + frame);
                partial = '';
                if (event === 'shutdown') {
                    shutdown = true;
                    break messages;
                }
                if ('work' in event) {
                    if (current !== undefined) throw new Error('The engine sent a second delivery before the first settled');
                    const controller = new AbortController();
                    const settled = Promise.resolve().then(() => perform(event.work, controller)).catch(fail).finally(() => { current = undefined; });
                    current = { job: event.work, controller, settled };
                } else if ('cancel' in event) {
                    const { id, delivery, reason } = event.cancel;
                    if (current?.job.id === id && current.job.delivery === delivery) current.controller.abort(reason);
                } else {
                    throw new Error('The engine returned an unknown worker event');
                }
            }
            partial += tail;
        }
    } catch (error) {
        fail(error);
    } finally {
        stop?.[Symbol.dispose]();
        closed = true;
        current?.controller.abort(failure ?? (shutdown ? 'shutdown' : 'lost'));
        child.stdin.end();
    }

    const [result] = await Promise.all([exit.promise, current?.settled]);
    if (failure !== undefined) throw failure;
    const ended = result.status === null ? `signal ${result.signal}` : `status ${result.status}`;
    if (result.status !== 0 || !shutdown) {
        throw new Error(`The queue worker exited with ${ended}${shutdown ? '' : ' before acknowledging shutdown'}`, refusal);
    }
}
