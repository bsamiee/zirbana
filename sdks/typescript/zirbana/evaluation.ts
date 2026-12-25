import { writeFileSync } from 'node:fs';
import { setSourceMapsSupport } from 'node:module';
import { join, relative, resolve } from 'node:path';
import { setInterval } from 'node:timers/promises';
import { pathToFileURL } from 'node:url';
import { format } from 'node:util';
import { authored, type Declaration, declared, isRecord, mapped, shown } from '#/values';

// --- [TYPES] ---------------------------------------------------------------------------

interface Note {
    readonly path: ReadonlyArray<string | number>;
    readonly site: Declaration['site'];
    readonly holds?: string;
}

interface Place extends Omit<Note, 'holds'> {
    readonly above: ReadonlyArray<unknown>;
    readonly collections: ReadonlyArray<unknown>;
}

interface Written {
    readonly value: unknown;
    readonly notes: ReadonlyArray<Note>;
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DOCUMENT]

const references = (value: unknown, { above, collections }: Place): ReadonlyArray<string> | undefined => {
    const declaration = declared(value);
    const tables = collections.values().map((rows) => Object.entries(rows as object));
    return (
        declaration === undefined || collections.includes(above.at(-1)) ? undefined
        : declaration.reference !== undefined ? [declaration.reference]
        : tables.find((rows) => rows.some(([, row]) => declared(row)?.kind === declaration.kind))?.filter(([, row]) => row === value).map(([key]) => key)
    );
};

const isScalar = (value: unknown): boolean =>
    value === null || typeof value === 'string' || typeof value === 'boolean' || (typeof value === 'number' && Math.abs(value) <= Number.MAX_SAFE_INTEGER);

const write = (given: unknown, place: Place): Written => {
    const { path, above, collections, site } = place;
    const keys = references(given, place);
    const encoded = given as { readonly toJSON?: unknown } | null | undefined;
    const value: unknown = keys?.length === 1 ? keys[0] : typeof encoded?.toJSON === 'function' ? encoded.toJSON() ?? given : given;
    const holds =
        keys?.length === 0 ? 'a request its app declares under no key'
        : keys !== undefined && keys.length > 1 ? `a request its app declares as ${keys.join(' and ')} (state one of these keys)`
        : above.includes(value) ? 'itself'
        : isScalar(value) || Array.isArray(value) || isRecord(value) ? undefined
        : shown(value);
    if (holds !== undefined || isScalar(value)) return { value, notes: holds === undefined ? [] : [{ path, site, holds }] };
    const declaration = declared(value);
    const owned = (declaration?.collections ?? []).map((field) => (value as { readonly [field: string]: unknown })[field]).filter((rows) => rows !== undefined);
    const within = { above: [...above, value], collections: [...owned, ...collections], site: declaration?.site ?? site };
    const rows = mapped(value, (row, step) => write(row, { ...within, path: [...path, step] })) as { readonly [step: string]: Written };
    return {
        value: mapped(rows, (row) => (row as Written).value),
        notes: [...(declaration?.site === undefined ? [] : [{ path, site: declaration.site }]), ...Object.values(rows).flatMap((row) => row.notes)],
    };
};

// --- [PROCESS]

const evaluate = async (folder: string, definition: string): Promise<ReadonlyArray<string>> => {
    const root = process.cwd();
    const exported = await import(pathToFileURL(resolve(definition)).href) as { readonly [name: string]: unknown };
    const backend = 'module.exports' in exported ? undefined : exported['default'];
    const { kind, site } = declared(backend) ?? { kind: 'backend' };
    const position = ([file, line]: NonNullable<Note['site']>) => [relative(root, file), line] as const;
    const written = (site: Note['site']) => (site === undefined ? '' : `, written at ${position(site).join(':')}`);
    const { value, notes } = write(backend, { path: [], above: [], collections: [], site: undefined });
    const refusals =
        !isRecord(backend) ? ['no backend: it has no default export, or one JSON cannot hold']
        : kind !== 'backend' ? [`no backend: its default export is ${shown(backend)}${written(site)}`]
        : notes.filter(({ holds }) => holds !== undefined).map(({ path, site, holds }) =>
            `a backend JSON cannot hold: the value at \`${path.map((step) => JSON.stringify([step])).join('')}\` holds ${holds}${written(site)}`);
    if (refusals.length === 0) {
        writeFileSync(join(folder, 'document.json'), JSON.stringify(value), { flag: 'wx' });
        writeFileSync(join(folder, 'positions.json'), JSON.stringify(notes.flatMap(({ path, site }) => (site ? [[path, ...position(site)]] : []))), { flag: 'wx' });
    }
    return refusals.map((refusal) => `\`${definition}\` declares ${refusal}`);
};

const drained = async (): Promise<void> => {
    for await (const _ of setInterval(1)) if (new Set(process.getActiveResourcesInfo()).isDisjointFrom(new Set(['SimpleWriteWrap', 'FSReqCallback']))) return;
};

// --- [ENTRY_POINTS] --------------------------------------------------------------------

const [folder, definition] = process.argv.slice(-2) as [string, string];
const faults: unknown[] = [];
const { promise: stopped, resolve: stop } = Promise.withResolvers<ReadonlyArray<unknown>>();
process.on('uncaughtException', (fault, origin) => {
    faults.push(fault);
    if (origin === 'unhandledRejection') process.exitCode = 1;
    stop([]);
});
process.once('beforeExit', () => { stop([`\`${definition}\` awaits a promise that nothing settles`]); });
setSourceMapsSupport(true);
faults.push(...await Promise.race([evaluate(folder, definition).catch((fault: unknown) => [fault]), stopped]));
if (faults.length > 0) process.exitCode = 1;
await drained();
process.stderr.write(faults.map((fault) => `${authored(format(fault))}\n`).join(''));
await drained();
process.exit();
