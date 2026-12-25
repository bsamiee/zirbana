import { writeFileSync } from 'node:fs';
import { findSourceMap, setSourceMapsSupport } from 'node:module';
import { isAbsolute, join, relative, resolve } from 'node:path';
import { setInterval } from 'node:timers/promises';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { format } from 'node:util';
import { type Declaration, declared, home, isRecord, mapped, shown } from '#/values';

// --- [TYPES] ---------------------------------------------------------------------------

type Site = readonly [file: string, line: number];

type Written = { readonly value?: unknown; readonly refused?: string | undefined };

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [AUTHORSHIP]

const isScript = (file: string): boolean => file.startsWith('file:') || isAbsolute(file);

const called = (declaration: Declaration | undefined): Site | undefined => {
    const { prepareStackTrace } = Error;
    Error.prepareStackTrace = (_call, [_build, _builder, ...callers]) => callers.find((caller) => isScript(`${caller.getFileName()}`));
    const caller = declaration?.call?.stack as NodeJS.CallSite | string | undefined;
    Error.prepareStackTrace = prepareStackTrace;
    if (typeof caller !== 'object') return undefined;
    const [script, line, column] = [`${caller.getFileName()}`, Number(caller.getLineNumber()), Number(caller.getColumnNumber())];
    const { fileName = script, lineNumber = line } = { ...findSourceMap(script)?.findOrigin(line, column) };
    return [relative(process.cwd(), fileName.startsWith('file:') ? fileURLToPath(fileName) : fileName), lineNumber];
};

const located = (site: Site | undefined): string => (site ? `${site.join(':')}: ` : '');

// --- [DOCUMENT]

const referred = (given: unknown, above: ReadonlyArray<unknown>): Written | undefined => {
    const { kind, reference } = declared(given) ?? {};
    const rows = (holder: unknown): unknown => declared(holder)?.rows?.get(kind);
    if (kind === undefined || rows(above.at(-2)) === above.at(-1)) return undefined;
    if (reference !== undefined) return { value: reference };
    const holder = above.findLast((each) => isRecord(rows(each)));
    const keys = Object.entries(rows(holder) ?? {}).filter(([, row]) => row === given).map(([key]) => key);
    const refused = `${shown(given)}, which ${shown(holder)} declares ${keys.length === 0 ? 'under no key' : `as ${keys.join(' and ')}. State one of these keys`}`;
    return holder === undefined ? undefined : keys.length === 1 ? { value: keys[0] } : { refused };
};

const encoded = (given: unknown, above: ReadonlyArray<unknown>): Written => {
    const toJSON = (given as { readonly toJSON?: unknown } | null | undefined)?.toJSON;
    const value: unknown = typeof toJSON === 'function' ? Reflect.apply(toJSON, given, []) ?? given : given;
    const isHeld =
        typeof value === 'number' ? Math.abs(value) <= Number.MAX_SAFE_INTEGER
        : typeof value === 'string' ? value.isWellFormed()
        : value === null || typeof value === 'boolean' || Array.isArray(value) || isRecord(value);
    return { value, refused: above.includes(value) ? 'itself' : isHeld ? undefined : `${shown(value)}${typeof value === 'string' ? ', which is no Unicode text' : ''}` };
};

const serialized = (backend: unknown) => {
    const positions: [path: ReadonlyArray<string | number>, ...Site][] = [];
    const refusals: string[] = [];
    const walk = (given: unknown, path: ReadonlyArray<string | number>, above: ReadonlyArray<unknown>, site?: Site): unknown => {
        const { value, refused } = referred(given, above) ?? encoded(given, above);
        const place = path.map((step) => (typeof step === 'number' ? `[${step}]` : `.${step}`)).join('').slice(1);
        const own = called(declared(value));
        if (own !== undefined) positions.push([path, ...own]);
        if (refused === undefined) return mapped(value, (row, key) => walk(row, [...path, key], [...above, value], own ?? site));
        return refusals.push(`a backend JSON cannot hold: ${located(site)}the value at \`${place}\` holds ${refused}`);
    };
    return { document: walk(backend, [], []), positions, refusals };
};

// --- [PROCESS]

const evaluate = async (folder: string, definition: string): Promise<ReadonlyArray<string>> => {
    const exported = await import(pathToFileURL(resolve(definition)).href) as { readonly [name: string]: unknown };
    const { default: backend } = exported;
    const declaration = declared(backend);
    const { refusals, ...written } = serialized(backend);
    const refused =
        !('default' in exported) || 'module.exports' in exported ? ['no backend: it has no default export']
        : !isRecord(backend) || (declaration?.kind ?? 'backend') !== 'backend' ? [`no backend: ${located(called(declaration))}its default export is ${shown(backend)}`]
        : refusals;
    if (refused.length === 0) for (const [name, content] of Object.entries(written)) writeFileSync(join(folder, `${name}.json`), JSON.stringify(content), { flag: 'wx' });
    return refused.map((refusal) => `\`${definition}\` declares ${refusal}`);
};

const drained = async (): Promise<void> => {
    for await (const _ of setInterval(1)) if (!process.getActiveResourcesInfo().some((request) => request === 'SimpleWriteWrap' || request.startsWith('FSReq'))) return;
};

// --- [ENTRY_POINTS] --------------------------------------------------------------------

const [folder, definition] = process.argv.slice(-2) as [string, string];
const faults: unknown[] = [];
const { promise: stopped, resolve: stop } = Promise.withResolvers<ReadonlyArray<unknown>>();
const { prepareStackTrace } = Error;
Error.prepareStackTrace = (error, trace) => {
    const { [home]: builders = new URL('.', import.meta.url).href } = error as { readonly [home]?: string };
    const authored = trace.filter((frame) => isScript(`${frame.getFileName()}`) && !`${frame.getFileName()}`.startsWith(builders));
    return prepareStackTrace(error, authored.length > 0 ? authored : trace.slice(0, 1)) as string;
};
setSourceMapsSupport(true);
process.on('uncaughtException', (fault) => { stop([]); faults.push(fault); });
process.once('beforeExit', () => { stop([`\`${definition}\` awaits a promise that nothing settles`]); });
faults.push(...await Promise.race([evaluate(folder, definition).catch((fault: unknown) => [fault]), stopped]));
await drained();
if (faults.length > 0) {
    process.exitCode = 1;
    process.stderr.write(faults.map((fault) => `${format(fault)}\n`).join(''));
    await drained();
}
process.exit();
