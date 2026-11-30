import { writeFileSync, writeSync } from 'node:fs';
import { constants } from 'node:os';
import { dirname, isAbsolute, join, relative, resolve, sep } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { format, inspect } from 'node:util';
import { called, held } from './kernel.ts';

// --- [TYPES] ---------------------------------------------------------------------------

type Path = ReadonlyArray<string | number>;

// --- [OPERATIONS] ----------------------------------------------------------------------

const sited = (value: object, path: Path): ReadonlyArray<readonly [Path, string, number]> => {
    const { [called]: stack }: { readonly [called]?: () => Error } = value;
    const frames: unknown = stack?.().stack;
    const [kernel, ...outer] = (Array.isArray(frames) ? frames : []).flatMap((frame: NodeJS.CallSite) => {
        const [name, line] = [frame.getFileName(), frame.getLineNumber()];
        const file = name?.startsWith('file:') === true ? fileURLToPath(name) : name;
        return typeof file === 'string' && isAbsolute(file) && line !== null && line > 0 ? [[file, line] as const] : [];
    });
    const writer = outer.find(([file]) => kernel !== undefined && !file.startsWith(`${dirname(kernel[0])}${sep}`));
    return writer === undefined ? [] : [[path, relative('.', writer[0]), writer[1]]];
};

const stated = (backend: unknown) => {
    const placed = new Map<object, { readonly holder: object; readonly path: Path }>();
    const sites: Array<readonly [Path, string, number]> = [];
    const refused: string[] = [];
    const holds = (holder: object | undefined, value: object): boolean =>
        holder !== undefined && (holder === value || holds(placed.get(holder)?.holder, value));
    const walked = function (this: object, key: string, value: unknown): unknown {
        const above = placed.get(this);
        const path: Path = above === undefined ? [] : [...above.path, Array.isArray(this) ? Number(key) : key];
        const unheld =
            (typeof value === 'number' && !Number.isFinite(value)) || typeof value === 'bigint' ? inspect(value)
            : held(value) && holds(this, value) ? 'itself'
            : undefined;
        if (unheld !== undefined) {
            refused.push(`the value at \`${path.map((step) => `[${JSON.stringify(step)}]`).join('')}\` holds ${unheld}`);
            return undefined;
        }
        if (!held(value)) return value;
        placed.set(value, { holder: this, path });
        sites.push(...sited(value, path));
        return value;
    };
    const kept = Error.prepareStackTrace;
    Error.prepareStackTrace = (_, frames) => frames;
    try {
        return { document: JSON.stringify(backend, walked), sites, refused };
    } finally {
        Error.prepareStackTrace = kept;
    }
};

const run = async (folder: string | undefined, definition: string | undefined): Promise<ReadonlyArray<string>> => {
    if (folder === undefined) return ['ZIRBANA_OUTDIR names no folder: the engine starts this runner and names the folder it reads'];
    if (definition === undefined) return ['no definition named: the engine starts this runner with the file it runs as its last argument'];
    const loaded: unknown = await import(pathToFileURL(resolve(definition)).href);
    const declared: { readonly [key: string]: unknown } = held(loaded) ? loaded : {};
    const { document, sites, refused } = stated(Object.is(declared['module.exports'], declared['default']) ? undefined : declared['default']);
    if (refused.length > 0) return refused.map((refusal) => `\`${definition}\` declares a backend JSON cannot hold: ${refusal}`);
    if (document === undefined) return [`\`${definition}\` declares no backend: it has no default export, or one JSON cannot hold`];
    writeFileSync(join(folder, 'document.json'), document, { flag: 'wx' });
    writeFileSync(join(folder, 'written.json'), JSON.stringify(sites), { flag: 'wx' });
    return [];
};

// --- [COMPOSITION] ---------------------------------------------------------------------

let report = Buffer.alloc(0);

const say = (value: unknown): void => {
    report = Buffer.concat([report, Buffer.from(`${format(value)}\n`)]);
};

const ended = (): void => {
    const pending = process.getActiveResourcesInfo().includes('SimpleWriteWrap');
    try {
        report = pending ? report : report.subarray(writeSync(2, report));
    } catch (error) {
        report = error instanceof Error && 'errno' in error && error.errno === -constants.errno.EAGAIN ? report : Buffer.alloc(0);
    }
    if (pending || report.length > 0) setTimeout(ended);
    else process.exit();
};

const { promise: thrown, reject: threw } = Promise.withResolvers<never>();
process.on('uncaughtException', threw);
process.on('unhandledRejection', (reason) => {
    say(reason);
    process.exitCode = 1;
});
const reports = await Promise.race([run(process.env['ZIRBANA_OUTDIR'], process.argv.slice(1).at(-1)), thrown]).catch((error: unknown) => [error]);
for (const line of reports) say(line);
if (reports.length > 0) process.exitCode = 1;
process.off('uncaughtException', threw).on('uncaughtException', say);
setImmediate(ended);
