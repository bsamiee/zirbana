import { type ChildProcessByStdio, spawn } from 'node:child_process';
import type { Readable, Writable } from 'node:stream';
import type { Socket } from 'node:net';
import { createInterface } from 'node:readline';
import { engine } from './platform.ts';
import type { Request } from './generated/zirbana.ts';

export interface RelationalDatabase {
    readonly host: string;
    readonly port: number;
    readonly user: string;
    readonly password: string;
    readonly database: string;
    readonly url: string;
    readonly poolUrl: string;
    readonly readUrl: string;
    readonly tls: boolean;
}

export type Fixed<Asked extends Request> = Asked extends { readonly postgres: unknown } ? RelationalDatabase : never;

export interface Options {
    readonly instance?: 'shared' | 'own';
}

interface Answer {
    readonly id: number | null;
    readonly result?: unknown;
    readonly error?: { readonly message: string };
}

interface Attached {
    readonly child: ChildProcessByStdio<Writable, Readable, null>;
    readonly waiting: Map<number, { resolve(value: unknown): void; reject(error: Error): void }>;
    next: number;
}

let attached: Promise<Attached> | undefined;

const attach = (): Promise<Attached> =>
    (attached ??= new Promise((resolve, reject) => {
        const found = engine();
        if (found === undefined) return reject(new Error('zirbana: the platform package of this computer is not installed, and its engine starts fixtures'));
        const child = spawn(found, ['session', 'attach'], { stdio: ['pipe', 'pipe', 'inherit'] });
        const state: Attached = { child, waiting: new Map(), next: 1 };
        const lines = createInterface({ input: child.stdout });
        const output = child.stdout as unknown as Socket;
        const waited = (): void => void (state.waiting.size === 0 ? output.unref() : output.ref());
        let held = false;
        lines.on('line', (line) => {
            const answer = JSON.parse(line) as Answer;
            if (!held) {
                held = true;
                waited();
                return answer.error === undefined ? resolve(state) : reject(new Error(`zirbana: the session process refused its hold: ${answer.error.message}`));
            }
            const waiting = answer.id === null ? undefined : state.waiting.get(answer.id);
            if (waiting === undefined) return;
            state.waiting.delete(answer.id as number);
            waited();
            if (answer.error === undefined) waiting.resolve(answer.result);
            else waiting.reject(new Error(`zirbana: ${answer.error.message}`));
        });
        child.on('error', reject);
        child.on('exit', (status) => {
            const ended = new Error(`zirbana: the engine child ended with status ${status}`);
            if (!held) reject(ended);
            for (const waiting of state.waiting.values()) waiting.reject(ended);
            state.waiting.clear();
        });
        child.unref();
        (child.stdin as unknown as Socket).unref();
    }));

const asked = async (method: string, params: object): Promise<unknown> => {
    const state = await attach();
    const id = state.next++;
    const answered = new Promise((resolve, reject) => state.waiting.set(id, { resolve, reject }));
    (state.child.stdout as unknown as Socket).ref();
    state.child.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', id, method, params })}\n`);
    return answered;
};

const relational = (values: Readonly<Record<string, string>>): RelationalDatabase => {
    const value = (property: string): string => values[property] ?? '';
    return {
        host: value('HOST'),
        port: Number(value('PORT')),
        user: value('USER'),
        password: value('PASSWORD'),
        database: value('DATABASE'),
        url: value('URL'),
        poolUrl: value('POOL_URL'),
        readUrl: value('READ_URL'),
        tls: value('TLS') === 'true',
    };
};

export const fixture = async <const Asked extends Request>(request: Asked, options: Options = {}): Promise<Fixed<Asked> & AsyncDisposable> => {
    const { handle, values } = (await asked('fixture', { request, instance: options.instance ?? 'shared' })) as { handle: number; values: Record<string, string> };
    const release = async (): Promise<void> => void (await asked('release', { handle }));
    return Object.defineProperty(relational(values), Symbol.asyncDispose, { value: release }) as Fixed<Asked> & AsyncDisposable;
};
