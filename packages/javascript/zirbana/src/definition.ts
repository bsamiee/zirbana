// The runner of the declaring package, which the engine starts in a definition's folder as `node --input-type=module --eval
// 'await import("zirbana/definition")' backend.ts`: it imports the definition as a module, so `import.meta.main` is false there, and writes its default export
// as `document.json`, with `written.json` beside it, into the folder `ZIRBANA_OUTDIR` names. A throw while the definition evaluates, or a default export no
// backend is, is reported after what stdout holds, and ends this process with status 1 once stderr drained too, however many timers the definition left, as
// Node ends `node backend.ts` on a throw, where an uncaught throw would drop what a pipe still holds.

import { writeFileSync } from 'node:fs';
import { join, relative, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { called } from './kernel.ts';

/** Folder of this package's modules, whose frames stand between a writer's call and the stack a builder holds. */
const own = fileURLToPath(new URL('.', import.meta.url));

/**
 * Each record of `value` a builder returned, by its path of keys and indexes, with the file, relative to the working folder, and the line of the first frame
 * of its stack whose file lies outside this package: the writer's call, whatever frames of this package stand between, since a runtime that drops a
 * builder's frame as a tail call leaves no fixed index to it.
 */
const placed = (value: unknown, path: ReadonlyArray<string | number>): ReadonlyArray<readonly [ReadonlyArray<string | number>, string, number]> => {
    if (typeof value !== 'object' || value === null) return [];
    const kept = Error.prepareStackTrace;
    Error.prepareStackTrace = (_, frames) => frames;
    const { stack }: { readonly stack?: unknown } = called in value && value[called] instanceof Error ? value[called] : {};
    Error.prepareStackTrace = kept;
    const sites = (Array.isArray(stack) ? stack : []).flatMap((frame: NodeJS.CallSite) => {
        const [name, line] = [frame.getFileName(), frame.getLineNumber()];
        const file = name?.startsWith('file:') ? fileURLToPath(name) : name;
        return file === null || line === null || file.startsWith(own) ? [] : [[path, relative('.', file), line] as const];
    });
    return [...sites.slice(0, 1), ...Object.entries(value).flatMap(([key, item]) => placed(item, [...path, Array.isArray(value) ? Number(key) : key]))];
};

const [, definition = ''] = process.argv;
const failed = (report: unknown) =>
    process.stdout.write('', () => {
        console.error(report);
        process.stderr.write('', () => process.exit(1));
    });
try {
    const declared: { readonly default?: unknown; readonly 'module.exports'?: unknown } = await import(pathToFileURL(resolve(definition)).href);
    // A module Node read as CommonJS holds its `module.exports` as its default export, which is no backend a definition exports.
    const document: string | undefined = Object.is(declared['module.exports'], declared.default) ? undefined : JSON.stringify(declared.default);
    const { ZIRBANA_OUTDIR: folder } = process.env;
    if (document === undefined) failed(`\`${definition}\` declares no backend: it has no default export, or one JSON cannot hold`);
    else if (folder === undefined) failed('ZIRBANA_OUTDIR names no folder: the engine starts this runner and names the folder it reads');
    else {
        writeFileSync(join(folder, 'document.json'), document, { flag: 'wx' });
        writeFileSync(join(folder, 'written.json'), JSON.stringify(placed(declared.default, [])), { flag: 'wx' });
    }
} catch (error) {
    failed(error);
}
