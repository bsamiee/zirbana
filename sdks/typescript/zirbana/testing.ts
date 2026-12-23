import { createInterface } from 'node:readline';
import { inspect } from 'node:util';
import type { Request } from './definition.ts';
import { Engine } from './engine.ts';
import { held } from './values.ts';

// --- [TYPES] ---------------------------------------------------------------------------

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

export type DatabaseRequest = Extract<Request, { readonly postgres: unknown }>;

type Values = Readonly<Record<string, string>>;

export interface Fixture<Resource> {
    readonly request: DatabaseRequest;
    readonly read: (values: Values) => Resource;
}

export interface FixtureOptions {
    readonly engine?: Engine;
    readonly instance?: 'shared' | 'own';
}

interface Refusal {
    readonly code: number;
    readonly message: string;
    readonly data?: unknown;
}

type Reply = { readonly id: number | null } & ({ readonly result: unknown } | { readonly error: Refusal });

type Ask = (method: 'fixture' | 'release', params: object) => Promise<unknown>;

export class FixtureError extends Error {
    override readonly name = 'FixtureError';
    readonly code: number;
    readonly data: unknown;

    constructor({ code, message, data }: Refusal) {
        super(message);
        this.code = code;
        this.data = data;
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const replies = (value: unknown): value is Reply =>
    held(value) &&
    (value['id'] === null || typeof value['id'] === 'number') &&
    ('result' in value || (held(value['error']) && typeof value['error']['code'] === 'number' && typeof value['error']['message'] === 'string'));

const parse = (line: string): Reply | undefined => {
    try {
        const value: unknown = JSON.parse(line);
        return replies(value) ? value : undefined;
    } catch {
        return undefined;
    }
};

const attach = (engine: Engine): Ask => {
    const child = engine.start(['internal', 'hold'], { stdio: ['pipe', 'pipe', 'inherit'] });
    const waiting = new Map<number | null, PromiseWithResolvers<unknown>>();
    let asked = 0;
    let ended: Error | undefined;
    const keepAlive = (): void => {
        const refer = waiting.size > 0 ? process.ref : process.unref;
        for (const handle of [child, child.stdin, child.stdout]) refer(handle);
    };
    const answer = (): Promise<unknown> => {
        const answered = Promise.withResolvers<unknown>();
        waiting.set(asked++, answered);
        keepAlive();
        return answered.promise;
    };
    const end = (cause: Error): void => {
        if (ended !== undefined) return;
        ended = cause;
        sessions.delete(engine);
        for (const answered of waiting.values()) answered.reject(cause);
        waiting.clear();
        child.stdin.end();
        keepAlive();
    };
    child.stdin.on('error', end);
    child.on('error', end);
    child.on('close', (status, signal) => { end(new Error(`The engine ended with ${signal ?? `status ${status}`}`)); });
    createInterface({ input: child.stdout }).on('line', (line) => {
        const reply = parse(line);
        const answered = reply && waiting.get(reply.id);
        if (reply === undefined || answered === undefined) {
            end(reply !== undefined && 'error' in reply ? new FixtureError(reply.error) : new Error(`The engine wrote ${inspect(line)}`));
            return;
        }
        waiting.delete(reply.id);
        if ('error' in reply) answered.reject(new FixtureError(reply.error));
        else answered.resolve(reply.result);
        keepAlive();
    });
    const attached = answer();
    return async (method, params) => {
        await attached;
        if (ended !== undefined) throw ended;
        const id = asked;
        const answered = answer();
        child.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', id, method, params })}\n`);
        return answered;
    };
};

const allocates = (value: unknown): value is { readonly handle: number; readonly values: Values } =>
    held(value) && typeof value['handle'] === 'number' && held(value['values']) && Object.values(value['values']).every((text) => typeof text === 'string');

const relationalDatabase = (values: Values): RelationalDatabase => {
    const text = (name: string): string => {
        const value = values[name];
        if (value === undefined) throw new TypeError(`The engine gave the database no ${name}`);
        return value;
    };
    const database = {
        host: text('HOST'),
        port: Number(text('PORT')),
        user: text('USER'),
        password: text('PASSWORD'),
        database: text('DATABASE'),
        url: text('URL'),
        poolUrl: text('POOL_URL'),
        readUrl: text('READ_URL'),
        tls: text('TLS') === 'true',
    };
    const value = (): RelationalDatabase => ({ ...database, password: '<hidden>', url: '<hidden>', poolUrl: '<hidden>', readUrl: '<hidden>' });
    return Object.defineProperties(database, { toJSON: { value }, [inspect.custom]: { value } });
};

// --- [COMPOSITION] ---------------------------------------------------------------------

const local = new Engine();

const sessions = new WeakMap<Engine, Ask>();

// --- [ENTRY_POINTS] --------------------------------------------------------------------

export function fixture<Resource extends object>(source: Fixture<Resource>, options?: FixtureOptions): Promise<Resource & AsyncDisposable>;
export function fixture(source: DatabaseRequest, options?: FixtureOptions): Promise<RelationalDatabase & AsyncDisposable>;
export async function fixture(source: DatabaseRequest | Fixture<object>, { engine = local, instance }: FixtureOptions = {}): Promise<object> {
    const { request, read } = 'read' in source ? source : { request: source, read: relationalDatabase };
    const ask = sessions.get(engine) ?? attach(engine);
    sessions.set(engine, ask);
    const allocated = await ask('fixture', { request, instance });
    if (!allocates(allocated)) throw new TypeError(`The engine answered a fixture with ${inspect(allocated)}`);
    let releasing: Promise<unknown> | undefined;
    const release = async (): Promise<void> => {
        releasing ??= ask('release', { handle: allocated.handle }).catch((cause: unknown) => {
            releasing = undefined;
            throw cause;
        });
        await releasing;
    };
    await using allocation = new AsyncDisposableStack();
    allocation.defer(release);
    const resource = read(allocated.values);
    allocation.move();
    return Object.freeze(Object.defineProperties(Object.create(Reflect.getPrototypeOf(resource)) as object, { ...Object.getOwnPropertyDescriptors(resource), [Symbol.asyncDispose]: { value: release } }));
}
