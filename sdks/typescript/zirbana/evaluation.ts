import { writeFileSync } from 'node:fs';
import { findSourceMap, registerHooks, setSourceMapsSupport } from 'node:module';
import { isAbsolute, join, relative, resolve } from 'node:path';
import { setInterval } from 'node:timers/promises';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { format } from 'node:util';
import { type Declaration, declared, isRecord, mapped, shown } from '#values';
import manifest from 'zirbana/package.json' with { type: 'json' };

// --- [TYPES] ---------------------------------------------------------------------------

type Site = readonly [file: string, line: number];

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SOURCE_LOCATIONS]

const isScript = (file: string): boolean => file.startsWith('file:') || isAbsolute(file);

const callSite = (declaration: Declaration | undefined): Site | undefined => {
    if (declaration?.call === undefined) return undefined;
    const { prepareStackTrace } = Error;
    Error.prepareStackTrace = (_call, [_build, _builder, ...callers]) => callers.find((caller) => isScript(`${caller.getFileName()}`));
    const caller = declaration.call.stack as NodeJS.CallSite | undefined;
    Error.prepareStackTrace = prepareStackTrace;
    if (caller === undefined) return undefined;
    const [script, line, column] = [`${caller.getFileName()}`, Number(caller.getLineNumber()), Number(caller.getColumnNumber())];
    const { fileName = script, lineNumber = line } = { ...findSourceMap(script)?.findOrigin(line, column) };
    return [relative(process.cwd(), fileName.startsWith('file:') ? fileURLToPath(fileName) : fileName), lineNumber];
};

const located = (site: Site | undefined): string => (site ? `${site.join(':')}: ` : '');

// --- [DOCUMENT]

const resolveReference = (given: unknown, ancestors: readonly unknown[]): { readonly value?: string; readonly refused?: string } | undefined => {
    const { kind, reference } = declared(given) ?? {};
    const rows = (holder: unknown): unknown => declared(holder)?.rows?.get(kind);
    if (kind === undefined || rows(ancestors.at(-2)) === ancestors.at(-1)) return undefined;
    if (reference !== undefined) return { value: reference };
    const holder = ancestors.findLast((each) => isRecord(rows(each)));
    if (holder === undefined) return undefined;
    const keys = Object.entries(rows(holder) ?? {}).flatMap(([key, row]) => row === given ? [key] : []);
    return keys.length === 1 && keys[0] !== undefined ? { value: keys[0] }
        : { refused: `${shown(given)}, which ${shown(holder)} declares ${keys.length === 0 ? 'under no key' : `as ${keys.join(' and ')}. State one of these keys`}` };
};

const jsonError = (value: unknown, ancestors: readonly unknown[]): string | undefined => {
    const isValid =
        typeof value === 'number' ? Math.abs(value) <= Number.MAX_SAFE_INTEGER
        : typeof value === 'string' ? value.isWellFormed()
        : value === null || typeof value === 'boolean' || Array.isArray(value) || isRecord(value);
    return ancestors.includes(value) ? 'itself' : isValid ? undefined : `${shown(value)}${typeof value === 'string' ? ', which is no Unicode text' : ''}`;
};

const serialize = (backend: unknown) => {
    const positions: [path: ReadonlyArray<string | number>, ...Site][] = [];
    const refusals: string[] = [];
    const walk = (given: unknown, path: readonly (string | number)[], ancestors: readonly unknown[], site?: Site): unknown => {
        const { value, refused } = resolveReference(given, ancestors) ?? { value: given, refused: jsonError(given, ancestors) };
        const own = callSite(declared(value));
        if (own !== undefined) positions.push([path, ...own]);
        if (refused === undefined) return mapped(value, (row, key) => walk(row, [...path, key], [...ancestors, value], own ?? site));
        const place = path.map((step) => (typeof step === 'number' ? `[${step}]` : `.${step}`)).join('').slice(1);
        return refusals.push(`a backend JSON cannot hold: ${located(site)}the value at \`${place}\` holds ${refused}`);
    };
    return { document: walk(backend, [], []), positions, refusals };
};

// --- [PROCESS]

const evaluate = async (folder: string, definition: string): Promise<ReadonlyArray<string>> => {
    const entry = pathToFileURL(resolve(definition)).href;
    registerHooks({
        resolve(specifier, context, nextResolve) {
            try {
                return nextResolve(specifier, context);
            } catch (error) {
                if (error instanceof Error && 'code' in error && error.code === 'ERR_MODULE_NOT_FOUND' &&
                    (specifier === manifest.name || specifier.startsWith(`${manifest.name}/`))) {
                    return nextResolve(specifier, { ...context, parentURL: import.meta.url });
                }
                throw error;
            }
        },
        load: (url, context, nextLoad) => nextLoad(url, url === entry ? { ...context, format: 'module-typescript' } : context),
    });
    const exported = await import(entry) as { readonly [name: string]: unknown };
    const { default: backend } = exported;
    const declaration = declared(backend);
    const { refusals, ...written } = serialize(backend);
    const refused =
        !('default' in exported) || 'module.exports' in exported ? ['no backend: it has no default export']
        : !isRecord(backend) || (declaration?.kind ?? 'backend') !== 'backend' ? [`no backend: ${located(callSite(declaration))}its default export is ${shown(backend)}`]
        : refusals;
    if (refused.length === 0) for (const [name, content] of Object.entries(written)) writeFileSync(join(folder, `${name}.json`), JSON.stringify(content));
    return refused.map((refusal) => `\`${definition}\` declares ${refusal}`);
};

const report = (fault: unknown): void => {
    process.exitCode = 1;
    process.stderr.write(`${format(fault)}\n`);
};

// --- [ENTRY_POINTS] --------------------------------------------------------------------

const [folder, definition] = process.argv.slice(-2) as [string, string];
const { promise: stopped, resolve: stop } = Promise.withResolvers<ReadonlyArray<unknown>>();
const { prepareStackTrace } = Error;
Error.prepareStackTrace = (error, trace) => {
    const authored = trace.filter((frame) => isScript(`${frame.getFileName()}`) && !`${frame.getFileName()}`.startsWith(new URL('.', import.meta.url).href));
    return prepareStackTrace(error, authored.length > 0 ? authored : trace.slice(0, 1)) as string;
};
setSourceMapsSupport(true);
process.on('uncaughtException', (fault) => { report(fault); stop([]); });
process.once('beforeExit', () => { stop([`\`${definition}\` awaits a promise that nothing settles`]); });
for (const fault of await Promise.race([evaluate(folder, definition).catch((error: unknown) => [error]), stopped])) report(fault);
for await (const _ of setInterval(1)) if (!process.getActiveResourcesInfo().some((request) => request === 'SimpleWriteWrap' || request.startsWith('FSReq'))) process.exit();
