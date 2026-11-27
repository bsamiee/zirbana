import { writeFileSync, writeSync } from 'node:fs';
import { dirname, isAbsolute, join, relative, resolve, sep } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { format } from 'node:util';
import { called } from './kernel.ts';

// --- [OPERATIONS] ----------------------------------------------------------------------

const placed = (value: unknown, path: ReadonlyArray<string | number>): ReadonlyArray<readonly [ReadonlyArray<string | number>, string, number]> => {
    if (typeof value !== 'object' || value === null) return [];
    const { [called]: stack }: { readonly [called]?: () => Error } = value;
    const frames: unknown = stack?.().stack;
    const [kernel, ...outer] = (Array.isArray(frames) ? frames : []).flatMap((frame: NodeJS.CallSite) => {
        const [name, line] = [frame.getFileName(), frame.getLineNumber()];
        const file = name?.startsWith('file:') ? fileURLToPath(name) : name;
        return typeof file === 'string' && isAbsolute(file) && line !== null && line > 0 ? [[file, line] as const] : [];
    });
    const site = outer.find(([file]) => kernel !== undefined && !file.startsWith(`${dirname(kernel[0])}${sep}`));
    const children = Object.entries(value).flatMap(([key, item]) => placed(item, [...path, Array.isArray(value) ? Number(key) : key]));
    return site === undefined ? children : [[path, relative('.', site[0]), site[1]], ...children];
};

const run = async (folder: string | undefined, definition: string | undefined): Promise<ReadonlyArray<string>> => {
    if (folder === undefined) return ['ZIRBANA_OUTDIR names no folder: the engine starts this runner and names the folder it reads'];
    if (definition === undefined) return ['no definition named: the engine starts this runner with the file it runs as its last argument'];
    const declared: { readonly default?: unknown; readonly 'module.exports'?: unknown } = await import(pathToFileURL(resolve(definition)).href);
    const document = Object.is(declared['module.exports'], declared.default)
        ? undefined
        : JSON.stringify(declared.default, (key, value: unknown) => {
              if (typeof value === 'number' && !Number.isFinite(value)) throw new TypeError(`${JSON.stringify(key)} holds ${value}, a number JSON cannot hold`);
              return value;
          });
    if (document === undefined) return [`\`${definition}\` declares no backend: it has no default export, or one JSON cannot hold`];
    const kept = Error.prepareStackTrace;
    Error.prepareStackTrace = (_, frames) => frames;
    try {
        const sites = JSON.stringify(placed(declared.default, []));
        writeFileSync(join(folder, 'document.json'), document, { flag: 'wx' });
        writeFileSync(join(folder, 'written.json'), sites, { flag: 'wx' });
    } finally {
        Error.prepareStackTrace = kept;
    }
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
        report = error instanceof Error && 'code' in error && error.code === 'EAGAIN' ? report : Buffer.alloc(0);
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
reports.forEach(say);
if (reports.length > 0) process.exitCode = 1;
process.off('uncaughtException', threw).on('uncaughtException', say);
setImmediate(ended);
