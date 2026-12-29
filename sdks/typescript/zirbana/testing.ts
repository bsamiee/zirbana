import { addAbortListener } from 'node:events';
import { realpathSync } from 'node:fs';
import { connectionFields, read, type Reading, type Values } from '#connections';
import { Engine } from '#engine';
import { exchange } from '#exchange';
import { type Declared, declared, mapped, shown } from '#values';

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SOURCES]

interface Reader<Connection extends object = object> {
    /** Name in the definition, such as `db`. The record a test asks for can give it another. */
    readonly key: string;
    /** Makes a connection from the values of a lease, such as `HOST` and `PORT`. */
    readonly read: (values: Values) => Connection;
}

/** A resource that `zirbana generate` wrote for an app, such as `fixtures.db`. */
interface Fixture<Connection extends object = object> extends Reader<Connection> {
    readonly request: object;
    /** What the definition states under `local` about servers. */
    readonly local?: object | undefined;
}

/** An app that `zirbana generate` wrote, as `fixtures.app`. */
interface AppFixture {
    readonly app: string;
    readonly resources: Readers;
    readonly processes: Readers;
}

type Readers = Readonly<Record<string, Reader>>;

type Builder = keyof typeof connectionFields;

type Resource = Fixture | Declared<Builder>;

type Resources = Readonly<Record<string, Resource>>;

type FixtureSource = AppFixture | Resource | Resources;

// --- [LEASES]

/** Operations on one server or process that belongs to the fixture alone. Address, logins and data stay. */
interface Controls {
    /** Ask it to end, and wait until it has. */
    readonly stop: Control;
    /** Kill it, so it finishes and saves nothing. */
    readonly crash: Control;
    /** Start it again, and wait until it is ready. */
    readonly start: Control;
}

type Control = (options?: Pick<FixtureOptions, 'signal'>) => Promise<void>;

/** What a fixture gives for its source: a connection, or a record with one per member. */
type Leased<Source, Members = unknown> =
    Source extends Reader<infer Connection> ? Connection & Members
    : Source extends Declared<infer Name extends Builder> ? Reading<(typeof connectionFields)[Name]> & Members
    : Source extends AppFixture ? { readonly resources: Leased<Source['resources'], Members>; readonly processes: Leased<Source['processes'], Controls> }
    : { readonly [Name in keyof Source]: Leased<Source[Name], Members> };

interface FixtureOptions<Instance extends 'shared' | 'own' = 'shared' | 'own'> {
    /** Engine to ask. Fixtures whose engines have the same settings share one process, which ends with the program. */
    readonly engine?: Engine | undefined;
    /** `shared` uses servers that other fixtures use too, and is the default. `own` starts servers for this fixture alone, with `stop`, `crash` and `start` on each. */
    readonly instance?: Instance | undefined;
    /** Ends the wait for the services, as the signal of a test does. A lease that arrives later is released. */
    readonly signal?: AbortSignal | undefined;
}

interface Plan {
    readonly request: object;
    readonly resources: Readers;
    readonly processes: Readers;
    readonly arrange: (resources: Readonly<Record<string, object>>, processes: object) => object;
}

interface Lease {
    readonly handle: number;
    readonly values: { readonly [Part in 'resources' | 'processes']?: Readonly<Record<string, Values>> } & { readonly variables: Readonly<Record<string, string>> };
}

type Reply = { readonly id: number; readonly result: unknown } | { readonly id: number | null; readonly error: Pick<FixtureError, 'code' | 'message' | 'data'> };

/** The engine refused a fixture, an operation on it or its release. */
class FixtureError extends Error {
    override readonly name = 'FixtureError';
    /** JSON-RPC error code. */
    readonly code: number;
    /** What the refusal is about, such as the path of an invalid field. */
    readonly data: unknown;

    constructor({ code, message, data }: Pick<FixtureError, 'code' | 'message' | 'data'>) {
        super(typeof data === 'string' ? `${message} (${data})` : message);
        this.code = code;
        this.data = data;
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SESSIONS]

const openSession = async (engine: Engine, forget: () => void) => {
    const { child, closed, messages, write } = await exchange(engine, 'hold').catch((error: unknown) => {
        forget();
        throw error;
    });
    const pending = new Map<Reply['id'], PromiseWithResolvers<unknown>>();
    const end = new AbortController();
    const updateReferences = (): void => {
        const refer = pending.size > 0 ? process.ref : process.unref;
        for (const handle of [child, child.stdout]) refer(handle);
    };
    updateReferences();
    const readReplies = async (): Promise<never> => {
        for await (const reply of messages as AsyncIterable<Reply>) {
            const request = pending.get(reply.id);
            if ('result' in reply) request?.resolve(reply.result);
            else if (request === undefined) throw new FixtureError(reply.error);
            else request.reject(new FixtureError(reply.error));
        }
        throw new Error(`The engine ended with ${await closed}. It wrote the cause to standard error`);
    };
    void readReplies().catch((cause: unknown) => {
        forget();
        end.abort(cause);
        child.stdin.end();
        for (const { reject } of pending.values()) reject(cause);
    });
    let last = 0;
    return async (method: 'acquire' | 'perform' | 'release', params: object): Promise<unknown> => {
        end.signal.throwIfAborted();
        const [id, reply] = [++last, Promise.withResolvers<unknown>()];
        pending.set(id, reply);
        updateReferences();
        try {
            write({ jsonrpc: '2.0', id, method, params });
            return await reply.promise;
        } finally {
            pending.delete(id);
            updateReferences();
        }
    };
};

const sessions = new Map<string, ReturnType<typeof openSession>>();

const findSession = (engine: Engine): ReturnType<typeof openSession> => {
    const environment = Object.entries(engine.environment).toSorted(([left], [right]) => (left < right ? -1 : 1));
    const settings = JSON.stringify([engine.executable, realpathSync.native(engine.directory), environment]);
    return sessions.getOrInsertComputed(settings, () => openSession(engine, () => { sessions.delete(settings); }));
};

const waitUntil = async <Result>(signal: AbortSignal | undefined, reply: Promise<Result>): Promise<Result> => {
    const { promise: aborted, resolve } = Promise.withResolvers<undefined>();
    using _listening = signal && addAbortListener(signal, () => { resolve(undefined); });
    return await Promise.race([reply, aborted.then(() => {
        signal?.throwIfAborted();
        return reply;
    })]);
};

// --- [REQUESTS]

const describe = (name: string, resource: Resource): Fixture => {
    const request = declared(resource)?.record as object | undefined;
    if (request === undefined) return resource as Fixture;
    const [[builder, { message, queue }]] = Object.entries(request) as [[Builder, { readonly message?: object; readonly queue?: { readonly message?: object } }]];
    const schema = message ?? queue?.message;
    return { key: name, request, read: (values) => read('fixture', ['', { ...connectionFields[builder], ...schema && { message: schema } }], values) };
};

const planResources = (resources: Resources): Plan => {
    const names = new Map<unknown, string>(Object.entries(resources).map(([name, resource]) => [resource, name]));
    const refuse = (value: unknown): never => { throw new TypeError(`A resource of this fixture uses ${shown(value)}, which is not leased with it`); };
    const serialize = (value: unknown): unknown => (declared(value) === undefined ? mapped(value, serialize) : names.get(value) ?? refuse(value));
    const described = Object.entries(resources).map(([name, resource]) => [name, describe(name, resource)] as const);
    return {
        request: { resources: described.map(([, { key, request, local }]) => ({ key, request: serialize(request), local })) },
        resources: Object.fromEntries(described),
        processes: {},
        arrange: (connections) => connections,
    };
};

const plan = (source: FixtureSource): Plan => {
    if ('app' in source && typeof source.app === 'string') {
        const { app, resources, processes } = source as AppFixture;
        return { request: { app }, resources, processes, arrange: (connections, running) => ({ resources: connections, processes: running }) };
    }
    const isResource = declared(source) !== undefined || ('read' in source && typeof source.read === 'function');
    return isResource
        ? { ...planResources({ resource: source as Resource }), arrange: ({ resource = {} }) => resource }
        : planResources(source as Resources);
};

// --- [LEASES]

const environments = new WeakMap<object, Lease['values']['variables']>();

const extend = (value: object, members: PropertyDescriptorMap): object =>
    Object.freeze(Object.create(Reflect.getPrototypeOf(value), { ...Object.getOwnPropertyDescriptors(value), ...members }) as object);

/**
 * Lease real services for one scope, which `await using` releases when it ends.
 *
 * @param source What to lease: a resource of an app (`fixtures.db`), a resource as its builder describes it (`postgres()`), a record of either, or a running app (`fixtures.app`).
 */
async function fixture<const Source extends FixtureSource, Instance extends 'shared' | 'own' = 'shared'>(
    source: Source, options?: FixtureOptions<Instance>,
): Promise<AsyncDisposable & Leased<Source, Instance extends 'own' ? Controls : unknown>>;
async function fixture(source: FixtureSource, { engine = new Engine(), instance, signal }: FixtureOptions = {}): Promise<object> {
    signal?.throwIfAborted();
    const { request, resources, processes, arrange } = plan(source);
    const ask = await waitUntil(signal, findSession(engine));
    const leasing = ask('acquire', { ...request, instance }) as Promise<Lease>;
    const release = async (): Promise<void> => {
        const { handle } = await leasing;
        await ask('release', { handle });
    };
    try {
        const { handle, values } = await waitUntil(signal, leasing);
        const connect = (part: 'resource' | 'process', readers: Readers, leased: Lease['values']['resources'] = {}): Readonly<Record<string, object>> =>
            Object.fromEntries(Object.entries(readers).map(([name, reader]) => {
                const control = (operation: keyof Controls): { readonly value: Control } =>
                    ({ value: async (options) => { await waitUntil(options?.signal, ask('perform', { handle, action: { [part]: reader.key, operation } })); } });
                const controls = part === 'process' || instance === 'own' ? { stop: control('stop'), crash: control('crash'), start: control('start') } : {};
                return [name, extend(reader.read(leased[reader.key] ?? {}), controls)];
            }));
        let releasing: Promise<void> | undefined;
        const connected = arrange(connect('resource', resources, values.resources), connect('process', processes, values.processes));
        const leased = extend(connected, { [Symbol.asyncDispose]: { value: () => (releasing ??= release()) } });
        environments.set(leased, values.variables);
        return leased;
    } catch (cause) {
        void release().catch(() => {});
        throw cause;
    }
}

/**
 * Variables an app would read its resources from, such as `ZIRBANA_DB_URL`, to test code of the app that calls `getDb()` itself.
 *
 * `Object.assign(process.env, variables(shop))` sets them for this process, and `getDb(variables(shop))` reads them without it.
 *
 * @param leased What `fixture` returned.
 */
const variables = (leased: AsyncDisposable): Readonly<Record<string, string>> => {
    const environment = environments.get(leased);
    if (environment === undefined) throw new TypeError(`${shown(leased)} is not what \`fixture\` returned`);
    return environment;
};

// --- [EXPORTS] -------------------------------------------------------------------------

export { type AppFixture, type Controls, type Fixture, fixture, FixtureError, type FixtureOptions, type FixtureSource, type Leased, type Reader, variables };
