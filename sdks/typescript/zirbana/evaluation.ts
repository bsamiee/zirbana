import { subscribe } from 'node:diagnostics_channel';
import { existsSync, realpathSync, writeFileSync } from 'node:fs';
import { findSourceMap, registerHooks, setSourceMapsSupport } from 'node:module';
import { isAbsolute, join, relative, resolve, sep } from 'node:path';
import { setInterval } from 'node:timers/promises';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { format } from 'node:util';
import { addressesOf, declared, isRecord, keysOf, mapped, shown, underKeys } from '#values';
import manifest from 'zirbana/package.json' with { type: 'json' };

// --- [TYPES] ---------------------------------------------------------------------------

type Site = readonly [file: string, line: number];

type Path = ReadonlyArray<string | number>;

type Resolution = { readonly value: unknown; readonly call?: Error | undefined } | { readonly refused: string };

/** Part of the document: its value or its rows, the builder call that declared it, and what JSON cannot hold of it. */
class Part {
    readonly path: Path;
    readonly value: unknown;
    readonly site: Site | undefined;
    readonly refusal: string | undefined;

    constructor(path: Path, value: unknown, site?: Site, refusal?: string) {
        this.path = path;
        this.value = value;
        this.site = site;
        this.refusal = refusal;
    }

    toJSON(): unknown {
        return this.value;
    }

    *walk(): Generator<Part, void> {
        const rows: readonly unknown[] = typeof this.value === 'object' ? Object.values(this.value ?? {}) : [];
        yield this;
        for (const row of rows) if (row instanceof Part) yield* row.walk();
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SOURCE_LOCATIONS]

const scriptOf = (frame: NodeJS.CallSite): string | undefined => {
    const file = frame.getFileName() ?? '';
    return file.startsWith('file:') || isAbsolute(file) ? file : undefined;
};

const callSite = (call: Error | undefined): Site | undefined => {
    const { prepareStackTrace } = Error;
    Error.prepareStackTrace = (_call, [_build, _builder, ...callers]) => callers.find((caller) => scriptOf(caller) !== undefined);
    const caller = call?.stack as NodeJS.CallSite | undefined;
    Error.prepareStackTrace = prepareStackTrace;
    const script = caller && scriptOf(caller);
    if (script === undefined) return undefined;
    const line = Number(caller?.getLineNumber());
    const { fileName = script, lineNumber = line } = { ...findSourceMap(script)?.findOrigin(line, Number(caller?.getColumnNumber())) };
    return [relative(process.cwd(), fileName.startsWith('file:') ? fileURLToPath(fileName) : fileName), lineNumber];
};

const located = (site: Site | undefined): string => (site ? `${site.join(':')}: ` : '');

// --- [DOCUMENT]

const resolveAddress = (given: unknown, producer: unknown, ancestors: readonly unknown[], write: (address: string) => unknown): Resolution => {
    const holdersIn = (declarations: readonly unknown[]): readonly unknown[] => declarations.filter((each) => keysOf(each, producer).length > 0);
    const nearest = holdersIn(ancestors).at(-1);
    const holders = nearest === undefined ? holdersIn([...declared(ancestors[0])?.rows?.values() ?? []].flat()) : [nearest];
    const [address, ...others] = addressesOf(producer, holders);
    return address === undefined ? { refused: `${shown(given)}, which no app declares` }
        : others.length === 0 ? { value: write(address) }
        : holders.length === 1 ? { refused: `${shown(given)}, which ${shown(holders[0])} declares ${underKeys(keysOf(holders[0], producer), 'Declare one for each key')}` }
        : { refused: `${shown(given)}, which is ${[address, ...others].join(' and ')}. Take it from one app, as \`api.resource(db)\` or \`api.setting(title)\` does` };
};

const resolveReference = (given: unknown, ancestors: readonly unknown[]): Resolution | undefined => {
    const { address, call, isRecorded, kind, output, outputs, reference } = declared(given) ?? {};
    const container = ancestors.at(-1);
    const rows = (holder: unknown): unknown => declared(holder)?.rows?.get(kind);
    const isTaken = address !== undefined && call !== undefined && !Array.isArray(container);
    if (kind === undefined || (!isTaken && ancestors.some((each) => rows(each) === container))) return undefined;
    if (output !== undefined) return resolveAddress(given, output.producer ?? given, ancestors, (from) => ({ output: { from, field: output.field } }));
    if (reference !== undefined) return { value: reference, call: isRecorded ? call : undefined };
    const holder = ancestors.findLast((each) => isRecord(rows(each)));
    if (holder === undefined) return outputs === undefined ? undefined : resolveAddress(given, given, ancestors, (only) => only);
    const keys = keysOf(holder, given);
    return keys.length === 1 ? { value: keys[0] }
        : { refused: `${shown(given)}, which ${shown(holder)} declares ${underKeys(keys, 'State one of these keys')}` };
};

const isJson = (value: unknown): boolean =>
    typeof value === 'number' ? Math.abs(value) <= Number.MAX_SAFE_INTEGER
    : typeof value === 'string' ? value.isWellFormed()
    : value === null || typeof value === 'boolean' || Array.isArray(value) || isRecord(value) || JSON.isRawJSON(value);

const resolveValue = (value: unknown, ancestors: readonly unknown[]): Resolution =>
    ancestors.includes(value) ? { refused: 'itself' }
    : isJson(value) ? { value }
    : { refused: `${shown(value)}${typeof value === 'string' ? ', which is no Unicode text' : ''}` };

const refusePart = (path: Path, refused: string, above: Site | undefined): Part => {
    const place = path.map((step) => (typeof step === 'number' ? `[${step}]` : `.${step}`)).join('').slice(1);
    return new Part(path, undefined, undefined, `${located(above)}the value at \`${place}\` holds ${refused}`);
};

const createData = (content: unknown, path: Path, ancestors: readonly unknown[], above: Site | undefined): Part => {
    const mark = declared(content);
    if (typeof content === 'bigint') return new Part(path, JSON.rawJSON(`${content}`));
    if (mark?.isValue || content === null || ['string', 'number', 'boolean'].includes(typeof content)) return createPart(content, path, ancestors, above);
    if (mark !== undefined || !(Array.isArray(content) || isRecord(content))) return refusePart(path, `${shown(content)}, which is neither plain data nor a value`, above);
    if (ancestors.includes(content)) return refusePart(path, 'itself', above);
    const tag = Array.isArray(content) ? 'array' : 'object';
    const rows = mapped(content, (row, key) => createData(row, [...path, tag, key], [...ancestors, content], above));
    return new Part(path, { [tag]: new Part([...path, tag], rows) });
};

const createPart = (given: unknown, path: Path = [], ancestors: readonly unknown[] = [], above?: Site): Part => {
    const resolution = resolveReference(given, ancestors) ?? resolveValue(given, ancestors);
    if ('refused' in resolution) return refusePart(path, resolution.refused, above);
    const { value } = resolution;
    const within = [...ancestors, value];
    const { call, data, record } = declared(value) ?? {};
    if (data !== undefined) return createData(data.content, path, within, above);
    if (record === undefined) return new Part(path, JSON.isRawJSON(value) ? value : mapped(value, (row, key) => createPart(row, [...path, key], within, above)), resolution.call && callSite(resolution.call));
    const site = callSite(call);
    const inner = createPart(record, path, within, site ?? above);
    return new Part(path, inner.value, inner.site ?? site, inner.refusal);
};

const serialize = (backend: unknown) => {
    const document = createPart(backend);
    const parts = [...document.walk()];
    return {
        written: { document, positions: parts.flatMap(({ path, site }) => (site ? [[path, ...site]] : [])) },
        refusals: parts.flatMap(({ refusal }) => (refusal === undefined ? [] : [`a backend JSON cannot hold: ${refusal}`])),
    };
};

// --- [READS]

const observeReads = () => {
    const paths = new Set<string>();
    const unseen = new Set<string>();
    subscribe('node:permission-model:fs', (message) => {
        if (isRecord(message) && message['permission'] === 'FileSystemRead' && typeof message['resource'] === 'string') paths.add(resolve(message['resource']));
    });
    for (const channel of ['addon', 'child', 'ffi', 'wasi', 'worker']) subscribe(`node:permission-model:${channel}`, () => { unseen.add(channel); });
    const isAuthored = (path: string): boolean => !path.split(sep).includes('node_modules') && !`${path}${sep}`.startsWith(`${import.meta.dirname}${sep}`);
    return {
        add: (path: string): void => { paths.add(path); },
        report: () => ({
            paths: [...new Set([...paths].flatMap((path) => (existsSync(path) ? [path, realpathSync(path)] : [path])))].filter((path) => isAuthored(path)),
            coverage: unseen.size === 0 ? 'lookups' : 'partial',
        }),
    };
};

// --- [PROCESS]

const load = async (definition: string, addRead: (path: string) => void): Promise<Readonly<Record<string, unknown>>> => {
    const entry = pathToFileURL(resolve(definition)).href;
    registerHooks({
        resolve(specifier, context, nextResolve) {
            try {
                return nextResolve(specifier, context);
            } catch (error) {
                if (!(error instanceof Error && 'code' in error && error.code === 'ERR_MODULE_NOT_FOUND')) throw error;
                if (specifier === manifest.name || specifier.startsWith(`${manifest.name}/`)) return nextResolve(specifier, { ...context, parentURL: import.meta.url });
                if ('url' in error && typeof error.url === 'string') addRead(fileURLToPath(error.url));
                throw error;
            }
        },
        load: (url, context, nextLoad) => nextLoad(url, url === entry ? { ...context, format: 'module-typescript' } : context),
    });
    return await import(entry) as Readonly<Record<string, unknown>>;
};

const evaluate = async (folder: string, definition: string): Promise<readonly string[]> => {
    const reads = observeReads();
    const exported = await load(definition, reads.add);
    const { default: backend } = exported;
    const { call, kind = 'backend' } = declared(backend) ?? {};
    const { written, refusals } = serialize(backend);
    const refused =
        !('default' in exported) || 'module.exports' in exported ? ['no backend: it has no default export']
        : !isRecord(backend) || kind !== 'backend' ? [`no backend: ${located(callSite(call))}its default export is ${shown(backend)}`]
        : refusals;
    if (refused.length === 0) for (const [name, content] of Object.entries({ ...written, reads: reads.report() })) writeFileSync(join(folder, `${name}.json`), JSON.stringify(content));
    return refused.map((refusal) => `\`${definition}\` declares ${refusal}`);
};

const finish = async (faults: readonly unknown[]): Promise<void> => {
    for (const fault of faults) {
        process.exitCode = 1;
        process.stderr.write(`${format(fault)}\n`);
    }
    for await (const _ of setInterval(1)) if (!process.getActiveResourcesInfo().some((request) => request === 'SimpleWriteWrap' || request.startsWith('FSReq'))) process.exit();
};

const hideOwnFrames = (): void => {
    const { prepareStackTrace } = Error;
    const own = new URL('.', import.meta.url).href;
    Error.stackTraceLimit = Number.POSITIVE_INFINITY;
    Error.prepareStackTrace = (error, trace) => {
        const authored = trace.filter((frame) => scriptOf(frame)?.startsWith(own) === false);
        return prepareStackTrace(error, authored.length > 0 ? authored : trace.slice(0, 1)) as string;
    };
};

// --- [ENTRY_POINTS] --------------------------------------------------------------------

const [folder = '', definition = ''] = process.argv.slice(-2);
hideOwnFrames();
setSourceMapsSupport(true);
process.on('uncaughtException', (fault) => { void finish([fault]); });
process.once('beforeExit', () => { void finish([`\`${definition}\` awaits a promise that nothing settles`]); });
await finish(await evaluate(folder, definition).catch((error: unknown) => [error]));
