import { writeFileSync } from 'node:fs';
import { isAbsolute, join, relative, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { called } from './kernel.ts';

const own = fileURLToPath(new URL('.', import.meta.url));

const placed = (value: unknown, path: ReadonlyArray<string | number>): ReadonlyArray<readonly [ReadonlyArray<string | number>, string, number]> => {
    if (typeof value !== 'object' || value === null) return [];
    const { [called]: stack }: { readonly [called]?: () => Error } = value;
    const frames: unknown = stack?.().stack;
    const site = (Array.isArray(frames) ? frames : [])
        .values()
        .map((frame: NodeJS.CallSite) => [frame.getFileName(), frame.getLineNumber()] as const)
        .map(([name, line]) => [name?.startsWith('file:') ? fileURLToPath(name) : name, line] as const)
        .find((held): held is readonly [string, number] => typeof held[0] === 'string' && held[1] !== null && isAbsolute(held[0]) && !held[0].startsWith(own));
    const children = Object.entries(value).flatMap(([key, item]) => placed(item, [...path, Array.isArray(value) ? Number(key) : key]));
    return site === undefined ? children : [[path, relative('.', site[0]), site[1]], ...children];
};

const definition = process.argv.length > 1 ? process.argv.at(-1) : undefined;
const failed = (report: unknown) =>
    process.stdout.write('', () => {
        console.error(report);
        process.stderr.write('', () => process.exit(1));
    });
const { ZIRBANA_OUTDIR: folder } = process.env;
try {
    if (folder === undefined) failed('ZIRBANA_OUTDIR names no folder: the engine starts this runner and names the folder it reads');
    else if (definition === undefined) failed('no definition named: the engine starts this runner with the file it runs as its last argument');
    else {
        const declared: { readonly default?: unknown; readonly 'module.exports'?: unknown } = await import(pathToFileURL(resolve(definition)).href);
        const document = Object.is(declared['module.exports'], declared.default) ? undefined : JSON.stringify(declared.default);
        if (document === undefined) failed(`\`${definition}\` declares no backend: it has no default export, or one JSON cannot hold`);
        else {
            const kept = Error.prepareStackTrace;
            Error.prepareStackTrace = (_, frames) => frames;
            try {
                writeFileSync(join(folder, 'document.json'), document, { flag: 'wx' });
                writeFileSync(join(folder, 'written.json'), JSON.stringify(placed(declared.default, [])), { flag: 'wx' });
            } finally {
                Error.prepareStackTrace = kept;
            }
        }
    }
} catch (error) {
    failed(error);
}
