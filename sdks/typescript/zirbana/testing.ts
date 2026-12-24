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

interface Session {
    users: number;
    readonly ask: (method: 'fixture' | 'release', params: object) => Promise<unknown>;
    readonly close: () => void;
}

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

const settle = (line: string, waiting: Map<number | null, PromiseWithResolvers<unknown>>): Error | undefined => {
    const reply = parse(line);
    const answered = reply && waiting.get(reply.id);
    if (reply === undefined || answered === undefined) {
        return reply !== undefined && 'error' in reply ? new FixtureError(reply.error) : new Error(`The engine wrote ${inspect(line)}`);
    }
    waiting.delete(reply.id);
    if ('error' in reply) answered.reject(new FixtureError(reply.error));
    else answered.resolve(reply.result);
    return undefined;
};

const attach = (engine: Engine): Session => {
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
        if (sessions.get(engine) === session) sessions.delete(engine);
        for (const answered of waiting.values()) answered.reject(cause);
        waiting.clear();
        child.stdin.end();
        keepAlive();
    };
    child.stdin.on('error', end);
    child.on('error', end);
    child.on('close', (status, signal) => { end(new Error(`The engine ended with ${signal ?? `status ${status}`}`)); });
    createInterface({ input: child.stdout }).on('line', (line) => {
        const failure = settle(line, waiting);
        if (failure === undefined) keepAlive();
        else end(failure);
    });
    const attached = answer();
    const session: Session = {
        users: 0,
        close: () => { end(new Error('The fixture session is closed')); },
        ask: async (method, params) => {
            await attached;
            if (ended !== undefined) throw ended;
            const id = asked;
            const answered = answer();
            child.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', id, method, params })}\n`);
            return answered;
        },
    };
    return session;
};

const allocates = (value: unknown): value is { readonly handle: number; readonly values?: unknown } =>
    held(value) && typeof value['handle'] === 'number' && Number.isSafeInteger(value['handle']) && value['handle'] > 0;

const hasValues = (value: unknown): value is Values =>
    held(value) && !Array.isArray(value) && Object.values(value).every((text) => typeof text === 'string');

const relationalDatabase = (values: Values): RelationalDatabase => {
    const text = (name: string): string => {
        const value = values[name];
        if (value === undefined) throw new TypeError(`The engine gave the database no ${name}`);
        return value;
    };
    const port = text('PORT');
    const tls = text('TLS');
    const number = Number(port);
    if (!Number.isInteger(number) || number < 1 || number > 65_535 || String(number) !== port) {
        throw new TypeError('The engine returned an invalid database port');
    }
    if (tls !== 'true' && tls !== 'false') throw new TypeError('The engine returned an invalid database TLS value');
    const database = {
        host: text('HOST'),
        port: number,
        user: text('USER'),
        password: text('PASSWORD'),
        database: text('DATABASE'),
        url: text('URL'),
        poolUrl: text('POOL_URL'),
        readUrl: text('READ_URL'),
        tls: tls === 'true',
    };
    const value = (): RelationalDatabase => ({ ...database, password: '<hidden>', url: '<hidden>', poolUrl: '<hidden>', readUrl: '<hidden>' });
    return Object.defineProperties(database, { toJSON: { value }, [inspect.custom]: { value } });
};

// --- [COMPOSITION] ---------------------------------------------------------------------

const local = new Engine();

const sessions = new WeakMap<Engine, Session>();

// --- [ENTRY_POINTS] --------------------------------------------------------------------

export function fixture<Resource extends object>(source: Fixture<Resource>, options?: FixtureOptions): Promise<Resource & AsyncDisposable>;
export function fixture(source: DatabaseRequest, options?: FixtureOptions): Promise<RelationalDatabase & AsyncDisposable>;
export async function fixture(source: DatabaseRequest | Fixture<object>, { engine = local, instance }: FixtureOptions = {}): Promise<object> {
    const { request, read } = 'read' in source ? source : { request: source, read: relationalDatabase };
    const session = sessions.getOrInsertComputed(engine, attach);
    session.users++;
    const leave = (): void => {
        if (--session.users === 0) session.close();
    };
    const { handle, values } = await session.ask('fixture', { request, instance }).then((value) => {
        if (!allocates(value)) throw new TypeError('The engine returned no fixture handle');
        return value;
    }).catch((cause: unknown) => {
        leave();
        throw cause;
    });
    let releasing: Promise<unknown> | undefined;
    const release = async (): Promise<void> => {
        releasing ??= session.ask('release', { handle }).then(leave, (cause: unknown) => {
            releasing = undefined;
            throw cause;
        });
        await releasing;
    };
    try {
        if (!hasValues(values)) throw new TypeError('The engine returned invalid fixture values');
        const resource = read(values);
        return Object.freeze(Object.defineProperties(Object.create(Reflect.getPrototypeOf(resource)) as object, { ...Object.getOwnPropertyDescriptors(resource), [Symbol.asyncDispose]: { value: release } }));
    } catch (cause) {
        await release().catch((cleanup: unknown) => {
            leave();
            throw new AggregateError([cause, cleanup], 'Fixture reading and release failed');
        });
        throw cause;
    }
}
