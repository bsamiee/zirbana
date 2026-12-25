import { fixtures, type RelationalDatabase } from '#/database';
import type { Request } from '#/definition';
import { Engine } from '#/engine';
import { exchange } from '#/exchange';

// --- [VALUES] --------------------------------------------------------------------------

const PENDING = 16;

// --- [TYPES] ---------------------------------------------------------------------------

export type { RelationalDatabase } from '#/database';

export type DatabaseRequest = Extract<Request, { readonly postgres: unknown }>;

/** A resource `zirbana generate` wrote for an app, such as `fixtures.db`. */
export interface Fixture<Resource> {
    readonly request: DatabaseRequest;
    /** Makes a plain record from the connection values the engine returns, such as `HOST` and `PORT`. */
    readonly read: (values: Readonly<Record<string, string>>) => Resource;
}

export interface FixtureOptions {
    /** Engine to ask. Each `Engine` keeps one process until the program ends, so share it between tests. */
    readonly engine?: Engine;
    /** `shared` gives the fixture a database on a server other fixtures use, and `own` a server of its own. */
    readonly instance?: 'shared' | 'own';
}

/** The engine refused to make or release a fixture. */
export class FixtureError extends Error {
    override readonly name = 'FixtureError';
    /** JSON-RPC error code. */
    readonly code: number;
    /** What the refusal is about, such as the path of an invalid field. */
    readonly data: unknown;

    constructor({ code, message, data }: Pick<FixtureError, 'code' | 'message' | 'data'>) {
        super(message);
        this.code = code;
        this.data = data;
    }
}

interface Refused<Id> {
    readonly id: Id;
    readonly error: ConstructorParameters<typeof FixtureError>[0];
}

type Reply = Refused<number> | { readonly id: number; readonly result: unknown };

// --- [OPERATIONS] ----------------------------------------------------------------------

const attach = (engine: Engine) => {
    const { child, closed, messages, send } = exchange<Reply | Refused<null>>(engine, 'hold');
    const waiting = new Map<number, { readonly message: object; readonly resolve: (reply: Reply) => void }>();
    let asked = 0;
    const answer = async (): Promise<never> => {
        for await (const reply of messages) {
            if (reply.id === null) throw new FixtureError(reply.error);
            waiting.get(reply.id)?.resolve(reply);
            if (waiting.delete(reply.id)) waiting.values().drop(PENDING - 1).take(1).forEach(({ message }) => { send(message); });
            if (waiting.size === 0) for (const handle of [child, child.stdout]) process.unref(handle);
        }
        throw new Error(`The engine ended with ${await closed ?? 'status 0'}`);
    };
    const ended = answer().finally(() => {
        sessions.delete(engine);
        child.stdin.end();
    });
    return async (method: 'fixture' | 'release', params: object): Promise<unknown> => {
        const { promise, resolve } = Promise.withResolvers<Reply>();
        const message = { jsonrpc: '2.0', id: ++asked, method, params };
        if (waiting.size === 0) for (const handle of [child, child.stdout]) process.ref(handle);
        if (waiting.size < PENDING) send(message);
        waiting.set(message.id, { message, resolve });
        const reply = await Promise.race([promise, ended]);
        if ('error' in reply) throw new FixtureError(reply.error);
        return reply.result;
    };
};

// --- [COMPOSITION] ---------------------------------------------------------------------

const local = new Engine();

const sessions = new WeakMap<Engine, ReturnType<typeof attach>>();

// --- [ENTRY_POINTS] --------------------------------------------------------------------

/** Gives one scope a real database with the app's schema, extensions and settings, which `await using` releases when the scope ends. */
export function fixture<Resource extends object>(source: Fixture<Resource>, options?: FixtureOptions): Promise<Resource & AsyncDisposable>;
/** Gives one scope a real database as `postgres(...)` describes it, which `await using` releases when the scope ends. */
export function fixture(source: DatabaseRequest, options?: FixtureOptions): Promise<RelationalDatabase & AsyncDisposable>;
export async function fixture(source: DatabaseRequest | Fixture<object>, { engine = local, instance }: FixtureOptions = {}): Promise<object> {
    const { request, read } = 'read' in source ? source : { ...fixtures.database, request: source };
    const ask = sessions.getOrInsertComputed(engine, attach);
    const { handle, values } = await ask('fixture', { request, instance }) as { readonly handle: number; readonly values: Parameters<typeof read>[0] };
    let releasing: Promise<unknown> | undefined;
    const release = async (): Promise<void> => {
        await (releasing ??= ask('release', { handle }).catch((cause: unknown) => {
            releasing = undefined;
            throw cause;
        }));
    };
    try {
        const resource = read(values);
        return Object.freeze(Object.create(Reflect.getPrototypeOf(resource), { ...Object.getOwnPropertyDescriptors(resource), [Symbol.asyncDispose]: { value: release } }) as object);
    } catch (cause) {
        await release().catch((unreleased: unknown) => { throw new AggregateError([cause, unreleased], 'The fixture could be neither read nor released'); });
        throw cause;
    }
}
