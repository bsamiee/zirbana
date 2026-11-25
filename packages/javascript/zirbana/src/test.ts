// `zirbana/test`: a fixture is the part value an app declares, started by the engine for one scope of test code. The first fixture of a process
// starts its engine child, `zirbana session attach`, from this computer's platform package, which holds the test run's session label and answers
// JSON-RPC 2.0 one message per line on its standard streams: `fixture` with `{ request, instance }`, answered by a handle and each value by its
// property, and `release` with that handle at the scope's end, which `await using` runs. The child is no reason for the process to stay alive,
// and its input closes as the process ends, a killed one among them, after which the session process removes what the run's label holds.

import { type ChildProcessByStdio, spawn } from 'node:child_process';
import type { Readable, Writable } from 'node:stream';
import type { Socket } from 'node:net';
import { createInterface } from 'node:readline';
import { engine } from './platform.ts';
import type { Request } from './generated/zirbana.ts';

/** A PostgreSQL database's values, as the app's file types its record. */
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

/** The record a fixture of `request` answers, by the form of the request (decision 503). */
export type Fixed<Asked extends Request> = Asked extends { readonly postgres: unknown } ? RelationalDatabase : never;

/** The server a fixture runs on: the test run's, or one of its own scope, for a test that stops a server or cuts its network. */
export interface Options {
    readonly instance?: 'shared' | 'own';
}

/** One answer of the engine child: its id, and its result or its error. */
interface Answer {
    readonly id: number | null;
    readonly result?: unknown;
    readonly error?: { readonly message: string };
}

/** The engine child of this process, its requests awaiting their answers by id, and the id of the next. */
interface Attached {
    readonly child: ChildProcessByStdio<Writable, Readable, null>;
    readonly waiting: Map<number, { resolve(value: unknown): void; reject(error: Error): void }>;
    next: number;
}

let attached: Promise<Attached> | undefined;

/** The engine child, started once per process, once it printed the answer to its hold. */
const attach = (): Promise<Attached> =>
    (attached ??= new Promise((resolve, reject) => {
        const found = engine();
        if (found === undefined) return reject(new Error('zirbana: the platform package of this computer is not installed, and its engine starts fixtures'));
        const child = spawn(found, ['session', 'attach'], { stdio: ['pipe', 'pipe', 'inherit'] });
        const state: Attached = { child, waiting: new Map(), next: 1 };
        const lines = createInterface({ input: child.stdout });
        // The child's output keeps the event loop alive while its hold or a request awaits an answer, and nothing else does.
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
        // The child and its input keep no event loop alive, so a test process ends as it would with none, closing the child's input.
        child.unref();
        (child.stdin as unknown as Socket).unref();
    }));

/** The result of one request to the engine child. */
const asked = async (method: string, params: object): Promise<unknown> => {
    const state = await attach();
    const id = state.next++;
    const answered = new Promise((resolve, reject) => state.waiting.set(id, { resolve, reject }));
    (state.child.stdout as unknown as Socket).ref();
    state.child.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', id, method, params })}\n`);
    return answered;
};

/** Each value of a PostgreSQL fixture by its record's field, its port a number. */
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

/**
 * A fixture of `request`, a value of the app's `fixtures` or a builder's request, for the scope that holds it: by default a fresh database per
 * test on one server per test run, copied from a template holding its extensions and structure, and with `instance: 'own'` a server of its own.
 * Its values are what a test passes where app code passes the record `resources()` returns, and the end of its scope releases it.
 */
export const fixture = async <const Asked extends Request>(request: Asked, options: Options = {}): Promise<Fixed<Asked> & AsyncDisposable> => {
    const { handle, values } = (await asked('fixture', { request, instance: options.instance ?? 'shared' })) as { handle: number; values: Record<string, string> };
    const release = async (): Promise<void> => void (await asked('release', { handle }));
    return Object.defineProperty(relational(values), Symbol.asyncDispose, { value: release }) as Fixed<Asked> & AsyncDisposable;
};
