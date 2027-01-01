import { setInterval } from 'node:timers';
import { connectionFields, type Fixture, read, type Reading, type Values } from '#connections';
import { Engine } from '#engine';
import { exchange, untilAborted } from '#exchange';
import { EngineError } from '#failure';
import type { FailureClass } from '#operations';
import { type Declared, declared, mapped, shown } from '#values';

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SOURCES]

/** An app that `zirbana generate` wrote, as `fixtures.app`. */
interface AppFixture {
    readonly app: string;
    readonly resources: Readers;
    readonly processes: Readers;
}

type Readers = Readonly<Record<string, Pick<Fixture<object>, 'key' | 'read'>>>;

type Builder = keyof typeof connectionFields;

type Resource = Fixture<object> | Declared<Builder>;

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
    Source extends { readonly read: (values: Values) => infer Connection } ? Connection & Members
    : Source extends Declared<infer Name extends Builder> ? Reading<(typeof connectionFields)[Name]> & Members
    : Source extends AppFixture ? { readonly resources: Leased<Source['resources'], Members>; readonly processes: Leased<Source['processes'], Controls> }
    : { readonly [Name in keyof Source]: Leased<Source[Name], Members> };

interface FixtureOptions<Instance extends 'shared' | 'own' = 'shared' | 'own'> {
    /** Engine to ask. Each fixture starts a process of it, which ends with the fixture or the program. */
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
    readonly values: Readonly<Record<'resources' | 'processes', Readonly<Record<string, Values>>>> & { readonly variables: Readonly<Record<string, string>> };
}

interface Refusal {
    readonly code: number;
    readonly message: string;
    readonly data?: string | { readonly class: FailureClass };
}

type Reply = { readonly result: unknown } | { readonly error: Refusal };

/** The engine refused a fixture, an operation on it or its release. */
class FixtureError extends Error {
    override readonly name = 'FixtureError';
    /** JSON-RPC error code. */
    readonly code: number;
    /** What a failure of the engine asks of the test, such as `retry`, or the path of an invalid field. */
    readonly data: Refusal['data'] | undefined;

    constructor({ code, message, data }: Refusal) {
        super(typeof data === 'string' ? `${message} (${data})` : message);
        this.code = code;
        this.data = data;
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ENGINE]

/** Start the engine of one fixture. It answers requests in their order, and gives back what it leased once its input ends. */
const hold = async (engine: Engine) => {
    const { child, closed, messages, write } = await exchange(engine, 'hold');
    for (const handle of [child, child.stdout]) process.unref(handle);
    return {
        ask: async (method: 'acquire' | 'perform' | 'release', params: object): Promise<unknown> => {
            using _waiting = setInterval(() => {}, 60_000);
            write({ jsonrpc: '2.0', id: 1, method, params });
            const { value: reply } = await messages.next() as IteratorResult<Reply, undefined>;
            if (reply === undefined) {
                child.kill();
                await closed;
                throw new EngineError('The engine of this fixture', child);
            }
            if ('error' in reply) throw new FixtureError(reply.error);
            return reply.result;
        },
        end: (): void => { child.stdin.end(); },
    };
};

// --- [REQUESTS]

const describe = (name: string, resource: Resource): Fixture<object> => {
    const request = declared(resource)?.record as object | undefined;
    if (request === undefined) return resource as Fixture<object>;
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
    await using scope = new AsyncDisposableStack();
    const { ask, end } = await hold(engine);
    scope.defer(end);
    const { handle, values } = await untilAborted(signal, ask('acquire', { ...request, instance })) as Lease;
    const connect = (part: 'resource' | 'process', readers: Readers, leased: Lease['values']['resources']): Readonly<Record<string, object>> =>
        Object.fromEntries(Object.entries(readers).map(([name, reader]) => {
            const control = (operation: keyof Controls): { readonly value: Control } =>
                ({ value: async (options) => { await untilAborted(options?.signal, ask('perform', { handle, action: { [part]: reader.key, operation } })); } });
            const controls = part === 'process' || instance === 'own' ? { stop: control('stop'), crash: control('crash'), start: control('start') } : {};
            return [name, extend(reader.read(leased[reader.key] ?? {}), controls)];
        }));
    const connected = arrange(connect('resource', resources, values.resources), connect('process', processes, values.processes));
    scope.defer(async () => { await ask('release', { handle }); });
    const lease = scope.move();
    const leased = extend(connected, { [Symbol.asyncDispose]: { value: () => lease.disposeAsync() } });
    environments.set(leased, values.variables);
    return leased;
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

export { type AppFixture, type Controls, fixture, FixtureError, type FixtureOptions, type FixtureSource, type Leased, variables };
