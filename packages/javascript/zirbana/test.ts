import { spawn } from 'node:child_process';
import { Socket } from 'node:net';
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

type Fixed<Asked extends Request> = Asked extends { readonly postgres: unknown } ? RelationalDatabase : never;

type Refusal = { readonly code: number; readonly message: string; readonly data?: unknown };

type Answer = { readonly id: number | null } & ({ readonly result: unknown } | { readonly error: Refusal });

type Reason =
    | { readonly _tag: 'Unstarted'; readonly binary: string }
    | { readonly _tag: 'Unwritten' }
    | { readonly _tag: 'Unread'; readonly line: string }
    | ({ readonly _tag: 'Refused' } & Refusal)
    | { readonly _tag: 'Ended'; readonly status: number | null; readonly signal: NodeJS.Signals | null };

type Ask = (method: 'fixture' | 'release', params: object) => Promise<unknown>;

// --- [ERRORS] --------------------------------------------------------------------------

class FixtureError extends Error {
    override readonly name: string = FixtureError.name;
    readonly reason: Reason;
    constructor(reason: Reason, options?: ErrorOptions) {
        const [subject, fields] = [`zirbana session attach ${reason._tag.toLowerCase()}`, Object.entries(reason).filter(([key]) => key !== '_tag')];
        super(fields.length === 0 ? subject : `${subject}: ${fields.map(([key, value]) => `${key} ${inspect(value)}`).join(', ')}`, options);
        this.reason = reason;
    }
}

// --- [SERVICES] ------------------------------------------------------------------------

let attached: Promise<Ask> | undefined;

const attach = (): Promise<Ask> => {
    const binary = executable();
    const child = spawn(binary, ['session', 'attach'], { stdio: ['pipe', 'pipe', 'inherit'] });
    const hold = Promise.withResolvers<unknown>();
    const waiting = new Map([[0, hold]]);
    const settled = (id: number, settle: (answered: PromiseWithResolvers<unknown>) => void): void => {
        const asked = waiting.get(id);
        waiting.delete(id);
        if (asked !== undefined) settle(asked);
        if (waiting.size === 0) child.unref();
    };
    const failed = (error: FixtureError): void => {
        for (const id of waiting.keys()) settled(id, ({ reject }) => { reject(error); });
    };
    let next = 1;
    const ask: Ask = (method, params) => {
        const id = next++;
        const line = `${JSON.stringify({ jsonrpc: '2.0', id, method, params })}\n`;
        const asked = Promise.withResolvers<unknown>();
        waiting.set(id, asked);
        child.ref();
        child.stdin.write(line, (error) => {
            if (error) settled(id, ({ reject }) => { reject(new FixtureError({ _tag: 'Unwritten' }, { cause: error })); });
        });
        return asked.promise;
    };
    createInterface({ input: child.stdout }).on('line', (line) => {
        const read = answered(line);
        if (read instanceof FixtureError) {
            failed(read);
            return;
        }
        const settle =
            'error' in read
                ? ({ reject }: PromiseWithResolvers<unknown>) => { reject(new FixtureError({ _tag: 'Refused', ...read.error })); }
                : ({ resolve }: PromiseWithResolvers<unknown>) => { resolve(read.result); };
        for (const id of read.id === null ? [...waiting.keys()] : [read.id]) settled(id, settle);
    });
    child.on('error', (cause) => { failed(new FixtureError({ _tag: 'Unstarted', binary }, { cause })); });
    child.stdin.on('error', (cause) => { failed(new FixtureError({ _tag: 'Unwritten' }, { cause })); });
    child.on('close', (status, signal) => {
        attached = undefined;
        failed(new FixtureError({ _tag: 'Ended', status, signal }));
    });
    return hold.promise.then(() => {
        for (const pipe of [child.stdin, child.stdout]) if (pipe instanceof Socket) pipe.unref();
        return ask;
    });
};

// --- [OPERATIONS] ----------------------------------------------------------------------

const answer = (value: unknown): value is Answer =>
    held(value) &&
    (typeof value['id'] === 'number' || value['id'] === null) &&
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

const fixed = (value: unknown): value is { readonly handle: number; readonly values: { readonly [key: string]: string } } =>
    held(value) &&
    typeof value['handle'] === 'number' &&
    held(value['values']) &&
    Object.values(value['values']).every((text) => typeof text === 'string');

export const fixture = async <const Asked extends Request>(
    request: Asked,
    options: { readonly instance?: 'shared' | 'own' } = {},
): Promise<Fixed<Asked> & AsyncDisposable> => {
    const ask = await (attached ??= attach());
    const given = await ask('fixture', { request, ...options });
    if (!fixed(given)) throw new FixtureError({ _tag: 'Unread', line: JSON.stringify(given) });
    const release = async (): Promise<void> => {
        await ask('release', { handle: given.handle });
    };
    try {
        return Object.defineProperty(relationalDatabase(given.values), Symbol.asyncDispose, { value: release }) as Fixed<Asked> & AsyncDisposable;
    } catch (refused) {
        await release();
        throw refused;
    }
};
