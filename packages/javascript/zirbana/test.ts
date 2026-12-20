import { spawn } from 'node:child_process';
import { Socket } from 'node:net';
import { resolve } from 'node:path';
import { createInterface } from 'node:readline';
import { inspect } from 'node:util';
import type { Request } from './generated/zirbana.ts';
import { executable, held, sealed } from './kernel.ts';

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

interface Session {
    readonly ready: Promise<void>;
    ask(method: 'fixture' | 'release', params: object): Promise<unknown>;
    release(): void;
    users: number;
}

// --- [ERRORS] --------------------------------------------------------------------------

export class FixtureError extends Error {
    override readonly name: string = FixtureError.name;
    readonly reason: Reason;
    constructor(reason: Reason, options?: ErrorOptions) {
        const [subject, fields] = [`zirbana session attach ${reason._tag.toLowerCase()}`, Object.entries(reason).filter(([key]) => key !== '_tag')];
        super(fields.length === 0 ? subject : `${subject}: ${fields.map(([key, value]) => `${key} ${inspect(value)}`).join(', ')}`, options);
        this.reason = reason;
    }
}

// --- [SERVICES] ------------------------------------------------------------------------

const attached = new Map<string, Session>();

const attach = (directory: string): Session => {
    const binary = executable();
    const child = spawn(binary, ['session', 'attach'], { cwd: directory, stdio: ['pipe', 'pipe', 'inherit'] });
    const hold = Promise.withResolvers<unknown>();
    const waiting = new Map([[0, hold]]);
    const pipes = [child.stdin, child.stdout].filter((pipe) => pipe instanceof Socket);
    let closed: FixtureError | undefined;
    const reference = (busy: boolean): void => {
        for (const resource of [child, ...pipes]) busy ? resource.ref() : resource.unref();
    };
    const settled = (id: number, settle: (answered: PromiseWithResolvers<unknown>) => void): void => {
        const asked = waiting.get(id);
        waiting.delete(id);
        if (asked !== undefined) settle(asked);
        if (waiting.size === 0) reference(false);
    };
    const unlist = (): void => {
        if (attached.get(directory) === session) attached.delete(directory);
    };
    const failed = (error: FixtureError): void => {
        if (closed !== undefined) return;
        closed = error;
        unlist();
        for (const id of waiting.keys()) settled(id, ({ reject }) => { reject(error); });
        child.stdin.end();
    };
    let next = 1;
    const session: Session = {
        ready: hold.promise.then(() => {}),
        users: 0,
        ask(method, params) {
            if (closed !== undefined) return Promise.reject(closed);
            const id = next++;
            const line = `${JSON.stringify({ jsonrpc: '2.0', id, method, params })}\n`;
            const asked = Promise.withResolvers<unknown>();
            waiting.set(id, asked);
            reference(true);
            child.stdin.write(line, (error) => {
                if (error) failed(new FixtureError({ _tag: 'Unwritten' }, { cause: error }));
            });
            return asked.promise;
        },
        release() {
            if (--session.users !== 0) return;
            unlist();
            child.stdin.end();
        },
    };
    createInterface({ input: child.stdout }).on('line', (line) => {
        const read = answered(line);
        if (read instanceof FixtureError) {
            failed(read);
            return;
        }
        if (read.id === null || !waiting.has(read.id)) {
            failed(read.id === null && 'error' in read ? new FixtureError({ _tag: 'Refused', ...read.error }) : new FixtureError({ _tag: 'Unread', line }));
            return;
        }
        settled(read.id, 'error' in read
            ? ({ reject }) => { reject(new FixtureError({ _tag: 'Refused', ...read.error })); }
            : ({ resolve }) => { resolve(read.result); });
    });
    child.on('error', (cause) => { failed(new FixtureError({ _tag: 'Unstarted', binary }, { cause })); });
    child.stdin.on('error', (cause) => { failed(new FixtureError({ _tag: 'Unwritten' }, { cause })); });
    child.on('close', (status, signal) => { failed(new FixtureError({ _tag: 'Ended', status, signal })); });
    return session;
};

// --- [OPERATIONS] ----------------------------------------------------------------------

const answer = (value: unknown): value is Answer =>
    held(value) &&
    value['jsonrpc'] === '2.0' &&
    ((typeof value['id'] === 'number' && Number.isSafeInteger(value['id'])) || value['id'] === null) &&
    ('result' in value) !== ('error' in value) &&
    ('result' in value || (held(value['error']) && typeof value['error']['code'] === 'number' && typeof value['error']['message'] === 'string'));

const answered = (line: string): Answer | FixtureError => {
    try {
        const value: unknown = JSON.parse(line);
        return answer(value) ? value : new FixtureError({ _tag: 'Unread', line });
    } catch (cause) {
        return new FixtureError({ _tag: 'Unread', line }, { cause });
    }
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
    const found: RelationalDatabase = sealed(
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

export const fixture = async (
    request: Extract<Request, { readonly postgres: unknown }>,
    { instance, directory = '.' }: { readonly instance?: 'shared' | 'own'; readonly directory?: string } = {},
): Promise<RelationalDatabase & AsyncDisposable> => {
    const root = resolve(directory);
    const session = attached.get(root) ?? attach(root);
    attached.set(root, session);
    session.users++;
    const given = await session.ready.then(() => session.ask('fixture', { request, instance })).then((value) => {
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
        return Object.assign(relationalDatabase(given.values), { [Symbol.asyncDispose]: release });
    } catch (refused) {
        await release().catch((cleanup: unknown) => {
            session.release();
            throw new AggregateError([refused, cleanup], 'Fixture decoding and release failed');
        });
        throw refused;
    }
};
