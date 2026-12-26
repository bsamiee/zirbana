import { fixtures, type RelationalDatabase } from '#database';
import type { Request } from '#definition';
import { Engine } from '#engine';
import { exchange } from '#exchange';

// --- [TYPES] ---------------------------------------------------------------------------

export type DatabaseRequest = Extract<Request, { readonly postgres: unknown }>;

/** A resource `zirbana generate` wrote for an app, such as `fixtures.db`. */
export interface Fixture<Resource> {
    readonly request: DatabaseRequest;
    /** Makes a plain record from the connection values the engine returns, such as `HOST` and `PORT`. */
    readonly read: (values: Readonly<Record<string, string>>) => Resource;
}

export interface FixtureOptions {
    /** Engine to ask. Each `Engine` keeps one process until the program ends, so share it between tests. */
    readonly engine?: Engine | undefined;
    /** `shared` gives the fixture a database on a server other fixtures use, and `own` a server of its own. */
    readonly instance?: 'shared' | 'own' | undefined;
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

type Reply =
    | { readonly id: number | null; readonly error: ConstructorParameters<typeof FixtureError>[0] }
    | { readonly id: number; readonly result: unknown };

// --- [OPERATIONS] ----------------------------------------------------------------------

const openSession = async (engine: Engine) => {
    const { child, closed, messages, write } = await exchange(engine, 'hold').catch((error: unknown) => {
        sessions.delete(engine);
        throw error;
    });
    const pending = new Map<Reply['id'], Pick<PromiseWithResolvers<unknown>, 'resolve' | 'reject'>>();
    const updateReferences = (): void => {
        const refer = pending.size > 0 ? process.ref : process.unref;
        for (const handle of [child, child.stdout]) refer(handle);
    };
    updateReferences();
    const readReplies = async (): Promise<never> => {
        for await (const reply of messages as AsyncIterable<Reply>) {
            if ('error' in reply && reply.id === null) throw new FixtureError(reply.error);
            const request = pending.get(reply.id);
            pending.delete(reply.id);
            updateReferences();
            if ('error' in reply) request?.reject(new FixtureError(reply.error));
            else request?.resolve(reply.result);
        }
        throw new Error(`The engine ended with ${await closed}`);
    };
    let ended: { readonly cause: unknown } | undefined;
    void readReplies().catch((cause: unknown) => {
        ended = { cause };
        sessions.delete(engine);
        child.stdin.end();
        pending.forEach(({ reject }) => { reject(cause); });
        pending.clear();
    });
    let sequence = 0;
    return (method: 'fixture' | 'release', params: object) => new Promise<unknown>((resolve, reject) => {
        if (ended) throw ended.cause;
        const id = ++sequence;
        write({ jsonrpc: '2.0', id, method, params });
        pending.set(id, { resolve, reject });
        updateReferences();
    });
};

const local = new Engine();
const sessions = new WeakMap<Engine, ReturnType<typeof openSession>>();

/** Gives one scope a real database with the app's schema, extensions and settings, which `await using` releases when the scope ends. */
export function fixture<Resource extends object>(source: Fixture<Resource>, options?: FixtureOptions): Promise<Resource & AsyncDisposable>;
/** Gives one scope a real database as `postgres(...)` describes it, which `await using` releases when the scope ends. */
export function fixture(source: DatabaseRequest, options?: FixtureOptions): Promise<RelationalDatabase & AsyncDisposable>;
export async function fixture(source: DatabaseRequest | Fixture<object>, { engine = local, instance }: FixtureOptions = {}): Promise<object> {
    const { request, read } = 'read' in source ? source : { read: fixtures.database.read, request: source };
    const ask = await sessions.getOrInsertComputed(engine, openSession);
    const { handle, values } = await ask('fixture', { request, instance }) as { readonly handle: number; readonly values: Parameters<Fixture<object>['read']>[0] };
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

// --- [EXPORTS] -------------------------------------------------------------------------

export type { RelationalDatabase };
