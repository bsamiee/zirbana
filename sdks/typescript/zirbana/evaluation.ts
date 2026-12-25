import { writeFileSync, writeSync } from 'node:fs';
import { constants } from 'node:os';
import { join, relative, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { format, inspect } from 'node:util';
import { type Declaration, declared, held } from '#/values';

// --- [TYPES] ---------------------------------------------------------------------------

type Path = ReadonlyArray<string | number>;

// --- [OPERATIONS] ----------------------------------------------------------------------

const printed = (
    value: { readonly [key: string]: unknown },
    { kind, reference }: Declaration,
    above: ReadonlyArray<readonly [object, Path]>,
): readonly [printed: unknown, refusal?: string] => {
    const [holder, field] = [above.at(-2)?.[0], above.at(-1)?.[1].at(-1)];
    if (declared(holder)?.collections?.some((name) => name === field)) return [value];
    if (reference !== undefined) return [reference];
    const collected = above.toReversed().values().flatMap(([node]) => (declared(node)?.collections ?? []).map((name) => Object.entries((node as { readonly [key: string]: object })[name] ?? {})));
    const keys = collected.find((rows) => rows.some(([, row]) => declared(row)?.kind === kind))?.filter(([, row]) => row === value).map(([key]) => key);
    return (
        keys === undefined ? [value]
        : keys.length === 1 ? [keys[0]]
        : [value, keys.length === 0 ? 'a request its app declares under no key' : `a request its app declares as ${keys.join(' and ')}. State one of these keys`]
    );
};

const serialize = (backend: unknown, root: string) => {
    const ancestors: Array<readonly [object, Path]> = [];
    const active = new Set<object>();
    const sites: Array<readonly [Path, string, number]> = [];
    const refused: string[] = [];
    const replace = function (this: object, key: string, given: unknown): unknown {
        while (ancestors.length > 0 && ancestors.at(-1)?.[0] !== this) {
            const departed = ancestors.pop();
            if (departed !== undefined) active.delete(departed[0]);
        }
        const above = ancestors.at(-1);
        const path: Path = above === undefined ? [] : [...above[1], Array.isArray(this) ? Number(key) : key];
        const declaration = declared(given);
        const [value, refusal] = held(given) && declaration !== undefined ? printed(given, declaration, ancestors) : [given];
        const unheld =
            refusal !== undefined ? refusal
            : typeof value === 'function' ? `the uncalled \`${value.name}\``
            : value === undefined || typeof value === 'symbol' || typeof value === 'bigint' || (typeof value === 'number' && (!Number.isFinite(value) || Number.isInteger(value) && !Number.isSafeInteger(value))) ? inspect(value)
            : held(value) && active.has(value) ? 'itself'
            : undefined;
        if (unheld !== undefined) {
            refused.push(`the value at \`${path.map((step) => `[${JSON.stringify(step)}]`).join('')}\` holds ${unheld}`);
            return undefined;
        }
        if (!held(value)) return value;
        active.add(value);
        ancestors.push([value, path]);
        if (declaration?.site !== undefined) sites.push([path, relative(root, declaration.site[0]), declaration.site[1]]);
        return value;
    };
    return { document: JSON.stringify(backend, replace), sites, refused };
};

const run = async (folder?: string, definition?: string): Promise<ReadonlyArray<string>> => {
    if (folder === undefined || definition === undefined) return ['the evaluator takes the folder it writes to and the definition it runs'];
    const root = process.cwd();
    const loaded: unknown = await import(pathToFileURL(resolve(definition)).href);
    const exported: { readonly [key: string]: unknown } = held(loaded) ? loaded : {};
    const backend = Object.is(exported['module.exports'], exported['default']) ? undefined : exported['default'];
    if (!held(backend)) return [`\`${definition}\` declares no backend: it has no default export, or one JSON cannot hold`];
    const { document, sites, refused } = serialize(backend, root);
    if (refused.length > 0) return refused.map((refusal) => `\`${definition}\` declares a backend JSON cannot hold: ${refusal}`);
    writeFileSync(join(folder, 'document.json'), document, { flag: 'wx' });
    writeFileSync(join(folder, 'positions.json'), JSON.stringify(sites), { flag: 'wx' });
    return [];
};

// --- [ENTRY_POINTS] --------------------------------------------------------------------

let report = Buffer.alloc(0);

const append = (value: unknown): void => {
    report = Buffer.concat([report, Buffer.from(`${format(value)}\n`)]);
};

const flush = (): void => {
    const pending = process.getActiveResourcesInfo().includes('SimpleWriteWrap');
    try {
        report = pending ? report : report.subarray(writeSync(2, report));
    } catch (error) {
        report = error instanceof Error && 'errno' in error && error.errno === -constants.errno.EAGAIN ? report : Buffer.alloc(0);
    }
    if (pending || report.length > 0) setTimeout(flush);
    else process.exit();
};

const { promise: thrown, reject } = Promise.withResolvers<never>();
process.on('uncaughtException', reject);
process.on('unhandledRejection', (reason) => {
    append(reason);
    process.exitCode = 1;
});
const reports = await Promise.race([run(...process.argv.slice(-2)), thrown]).catch((error: unknown) => [error]);
for (const line of reports) append(line);
if (reports.length > 0) process.exitCode = 1;
process.off('uncaughtException', reject).on('uncaughtException', append);
setImmediate(flush);
