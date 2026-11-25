// The runner of the declaring package, which the engine starts in a definition's folder as
// `node --input-type=module --eval 'await import("zirbana/definition")' backend.ts`: it imports the definition, the last argument in Node, Bun, and
// Deno alike, as a module, so `import.meta.main` is false there, and writes its default export as `document.json`, with `written.json` beside it,
// into the folder `ZIRBANA_OUTDIR` names. A throw while the definition evaluates, or a default export no backend is, is reported after what stdout
// holds, and ends this process with status 1 once stderr drained too, however many timers the definition left, as Node ends `node backend.ts` on a
// throw, where an uncaught throw would drop what a pipe still holds.

import { writeFileSync } from 'node:fs';
import { isAbsolute, join, relative, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { called } from './kernel.ts';

/** Folder of this package's modules, whose frames stand between a writer's call and the stack a builder holds. */
const own = fileURLToPath(new URL('.', import.meta.url));

/**
 * Each record of `value` a builder returned, by its path of keys and indexes, with the file, relative to the working folder, and the line of the
 * first frame of its stack in a file outside this package: the writer's call, whatever frames of this package stand between, since Bun drops a
 * builder's frame as a tail call. Node and Deno name a file by its URL and Bun by its path, and a native frame names none, `null` in Node and Deno
 * and `[unknown]` in Bun, as a frame of `new Function` or `eval` names none, `undefined` in Node and Deno.
 */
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

// The definition is the last argument in Node, Bun, and Deno alike, after the runtime, which Deno follows with the module it evaluates.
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
        // A module Node read as CommonJS holds its `module.exports` as its default export, which is no backend a definition exports.
        const document = Object.is(declared['module.exports'], declared.default) ? undefined : JSON.stringify(declared.default);
        if (document === undefined) failed(`\`${definition}\` declares no backend: it has no default export, or one JSON cannot hold`);
        else {
            // Each stack a builder holds is read as its frames, and a throw after reports its own stack as text again.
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
