import { spawn } from 'node:child_process';
import { resolve } from 'node:path';
import { createInterface } from 'node:readline';
import { inspect } from 'node:util';
import type { Request } from './definition.ts';
import { executable } from './engine.ts';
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

type Refusal = { readonly code: number; readonly message: string; readonly data?: unknown };

type Answer = { readonly id: number | null } & ({ readonly result: unknown } | { readonly error: Refusal });

type Reason =
    | { readonly _tag: 'Unstarted'; readonly binary: string }
    | { readonly _tag: 'Unwritten' }
    | { readonly _tag: 'Unread'; readonly line: string }
    | ({ readonly _tag: 'Refused' } & Refusal)
    | { readonly _tag: 'Ended'; readonly status: number | null; readonly signal: NodeJS.Signals | null };

type DatabaseRequest = Extract<Request, { readonly postgres: unknown }>;

interface Fixture<T> {
    readonly request: DatabaseRequest;
    readonly read: (values: Readonly<Record<string, string>>) => T;
}

interface Options {
    readonly directory?: string;
    readonly instance?: 'shared' | 'own';
}

export class FixtureError extends Error {
    override readonly name: string = FixtureError.name;
    readonly reason: Reason;
    constructor(reason: Reason, options?: ErrorOptions) {
        const [subject, fields] = [`zirbana internal hold ${reason._tag.toLowerCase()}`, Object.entries(reason).filter(([key]) => key !== '_tag')];
        super(fields.length === 0 ? subject : `${subject}: ${fields.map(([key, value]) => `${key} ${inspect(value)}`).join(', ')}`, options);
        this.reason = reason;
    }
}

interface Session {
    ask(method: 'fixture' | 'release', params: object): Promise<unknown>;
    release(): void;
    users: number;
}

const attached = new Map<string, Session>();

const attach = (directory: string): Session => {
    const binary = executable();
    const child = spawn(binary, ['internal', 'hold'], { cwd: directory, stdio: ['pipe', 'pipe', 'inherit'] });
    const hold = Promise.withResolvers<unknown>();
    const waiting = new Map([[0, hold]]);
    const pipes = [child, child.stdin, child.stdout];
    let closed: FixtureError | undefined;
    let next = 1;
    const end = (): void => {
        if (attached.get(directory) === session) attached.delete(directory);
        child.stdin.end();
        pipes.forEach((pipe) => { process.unref(pipe); });
    };
    const fail = (error: FixtureError): void => {
        if (closed !== undefined) return;
        closed = error;
        for (const asked of waiting.values()) asked.reject(error);
        waiting.clear();
        end();
    };
    const session: Session = {
        users: 0,
        async ask(method, params) {
            await hold.promise;
            if (closed !== undefined) throw closed;
            const id = next++;
            const line = `${JSON.stringify({ jsonrpc: '2.0', id, method, params })}\n`;
            const asked = Promise.withResolvers<unknown>();
            waiting.set(id, asked);
            pipes.forEach((pipe) => { process.ref(pipe); });
            child.stdin.write(line, (cause) => {
                if (cause) fail(new FixtureError({ _tag: 'Unwritten' }, { cause }));
            });
            return asked.promise;
        },
        release() {
            if (--session.users === 0) end();
        },
    };
    createInterface({ input: child.stdout }).on('line', (line) => {
        const error = receive(line, waiting);
        if (error !== undefined) fail(error);
        else if (waiting.size === 0) pipes.forEach((pipe) => { process.unref(pipe); });
    });
    child.on('error', (cause) => { fail(new FixtureError({ _tag: 'Unstarted', binary }, { cause })); });
    child.stdin.on('error', (cause) => { fail(new FixtureError({ _tag: 'Unwritten' }, { cause })); });
    child.on('close', (status, signal) => { fail(new FixtureError({ _tag: 'Ended', status, signal })); });
    return session;
};

// --- [OPERATIONS] ----------------------------------------------------------------------

const answer = (value: unknown): value is Answer =>
    held(value) &&
    value['jsonrpc'] === '2.0' &&
    ((typeof value['id'] === 'number' && Number.isSafeInteger(value['id'])) || value['id'] === null) &&
    ('result' in value) !== ('error' in value) &&
    ('result' in value || (held(value['error']) && typeof value['error']['code'] === 'number' && typeof value['error']['message'] === 'string'));

function receive(line: string, waiting: Map<number, PromiseWithResolvers<unknown>>): FixtureError | undefined {
    try {
        const value: unknown = JSON.parse(line);
        if (!answer(value)) return new FixtureError({ _tag: 'Unread', line });
        if (value.id === null && 'error' in value) return new FixtureError({ _tag: 'Refused', ...value.error });
        const asked = value.id === null ? undefined : waiting.get(value.id);
        if (value.id === null || asked === undefined) return new FixtureError({ _tag: 'Unread', line });
        waiting.delete(value.id);
        if ('error' in value) asked.reject(new FixtureError({ _tag: 'Refused', ...value.error }));
        else asked.resolve(value.result);
        return undefined;
    } catch (cause) {
        return new FixtureError({ _tag: 'Unread', line }, { cause });
    }
}

const redaction = Object.defineProperty({}, 'toJSON', {
    value(this: object): object {
        return Object.fromEntries(
            Object.entries(Object.getOwnPropertyDescriptors(this)).map(([key, field]) => [
                key,
                field.get === undefined ? field.value : '<hidden>',
            ]),
        );
    },
});

const redacted = <const Fields extends object>(fields: Fields, secret: ReadonlyArray<keyof Fields>): Fields => {
    Reflect.setPrototypeOf(
        Object.defineProperties(
            fields,
            Object.fromEntries(
                secret.map((key) => {
                    const value = fields[key];
                    return [key, { get: () => value, enumerable: true }];
                }),
            ),
        ),
        redaction,
    );
    return fields;
};

const relationalDatabase = (values: { readonly [key: string]: string }): RelationalDatabase => {
    const refused: string[] = [];
    const read = (name: string): string | undefined => {
        const value = values[name];
        if (value === undefined) refused.push(`${name} is not set`);
        return value;
    };
    const text = (name: string): string => read(name) ?? '';
    const port = (name: string): number => {
        const value = read(name);
        if (value !== undefined && !(/^[1-9][0-9]{0,4}$/u.test(value) && Number(value) <= 65_535)) {
            refused.push(`${name} holds ${JSON.stringify(value)}, not a port from 1 to 65535`);
        }
        return Number(value);
    };
    const flag = (name: string): boolean => {
        const value = read(name);
        if (value !== undefined && value !== 'true' && value !== 'false') {
            refused.push(`${name} holds ${JSON.stringify(value)}, not true or false`);
        }
        return value === 'true';
    };
    const found: RelationalDatabase = redacted(
        {
            host: text('HOST'),
            port: port('PORT'),
            user: text('USER'),
            password: text('PASSWORD'),
            database: text('DATABASE'),
            url: text('URL'),
            poolUrl: text('POOL_URL'),
            readUrl: text('READ_URL'),
            tls: flag('TLS'),
        },
        ['password', 'url', 'poolUrl', 'readUrl'],
    );
    if (refused.length > 0) throw new Error(`relational-database values cannot be read: ${refused.join(', ')}`);
    return found;
};

const credentials = (value: unknown): value is Record<string, string> =>
    held(value) && !Array.isArray(value) && Object.values(value).every((text) => typeof text === 'string');

export function fixture<T extends object>(source: Fixture<T>, options?: Options): Promise<T & AsyncDisposable>;
export function fixture(source: DatabaseRequest, options?: Options): Promise<RelationalDatabase & AsyncDisposable>;
export async function fixture(source: DatabaseRequest | Fixture<object>, { instance, directory = '.' }: Options = {}): Promise<AsyncDisposable> {
    const { request, read } = 'read' in source ? source : { request: source, read: relationalDatabase };
    const root = resolve(directory);
    const session = attached.get(root) ?? attach(root);
    attached.set(root, session);
    session.users++;
    const given = await session.ask('fixture', { request, instance }).then((value) => {
        const handle = held(value) && value['handle'];
        if (typeof handle !== 'number' || !Number.isSafeInteger(handle) || handle <= 0) throw new FixtureError({ _tag: 'Unread', line: JSON.stringify(value) });
        return { handle, values: held(value) && value['values'] };
    }).catch((cause: unknown) => {
        session.release();
        throw cause;
    });
    let releasing: Promise<void> | undefined;
    const release = (): Promise<void> =>
        releasing ??= session.ask('release', { handle: given.handle }).then(session.release, (cause: unknown) => {
            releasing = undefined;
            throw cause;
        });
    try {
        if (!credentials(given.values)) throw new FixtureError({ _tag: 'Unread', line: JSON.stringify(given) });
        const decoded = read(given.values);
        const resource = Object.defineProperties({ [Symbol.asyncDispose]: release }, Object.getOwnPropertyDescriptors(decoded));
        Reflect.setPrototypeOf(resource, Reflect.getPrototypeOf(decoded));
        return Object.freeze(resource);
    } catch (refused) {
        await release().catch((cleanup: unknown) => {
            session.release();
            throw new AggregateError([refused, cleanup], 'Fixture decoding and release failed');
        });
        throw refused;
    }
}
