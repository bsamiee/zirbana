import { existsSync } from 'node:fs';
import { join } from 'node:path';
import { argv, cwd, env, stdout } from 'node:process';
import { inspect } from 'node:util';

type Values = Readonly<Record<string, string | undefined>>;

type Read = (values?: Values) => unknown;

interface Bindings {
    readonly resources: (values?: Values) => object;
    readonly loadResources?: (url: string) => Promise<object>;
    readonly fixtures?: { readonly app: Readonly<Record<'resources' | 'processes', Readonly<Record<string, { readonly key: string; readonly request?: unknown; readonly local?: unknown; readonly read: Read }>>>> };
}

const print = (...cells: readonly unknown[]): void => { stdout.write(`${cells.map(String).join('\u001F')}\u001E`); };

const cells = (name: string, held: unknown): readonly (readonly [string, unknown])[] =>
    typeof held === 'object' && held !== null
        ? Object.getOwnPropertyNames(held).filter((property) => property !== 'role').flatMap((property) => cells(name + property, Reflect.get(held, property)))
        : [[name, held ?? 'absent']];

const given = (app: string): Values => Object.fromEntries(Object.entries(env).filter(([name]) => name.startsWith(`${app}/`)).map(([name, text]) => [name.slice(app.length + 1), text]));

const report = async (app: string, form: string, entry: string, read: () => unknown): Promise<void> => {
    try {
        const found = await read();
        for (const [name, held] of cells(entry, found)) print(app, form, name, held);
        const logged = typeof found === 'object'
            ? [found, { ...found }, structuredClone(found)].flatMap((copy) => [JSON.stringify(copy), inspect(copy, { depth: null }), inspect(copy, { customInspect: false, depth: null })])
            : [];
        for (const text of logged) print(app, 'printed', entry, text);
    } catch (error) {
        if (!(error instanceof Error) || error.constructor !== Error) throw error;
        print(app, `${form} refused`, entry, error.message);
    }
};

await Promise.all(argv.slice(2).map(async (app) => {
    const script = join(cwd(), `${app}.js`);
    const bindings = await import(existsSync(script) ? script : join(cwd(), `${app}.ts`)) as Bindings;
    const values = app === 'server' ? undefined : given(app);
    await report(app, 'whole', '', () => bindings.loadResources?.(`data:application/json,${encodeURIComponent(JSON.stringify(values))}`) ?? bindings.resources(values));
    const readers = Object.entries(bindings as unknown as Readonly<Record<string, Read>>).filter(([exported]) => exported.startsWith('get'));
    await Promise.all(readers.map(([exported, read]) => report(app, 'alone', exported.slice(3), () => read(values))));
    for (const [entry, { key, request, local }] of Object.entries(bindings.fixtures?.app.resources ?? {})) print(app, 'fixture', entry, JSON.stringify([key, request, local]));
    const processes = Object.entries(bindings.fixtures?.app.processes ?? {});
    for (const [name, held] of processes.flatMap(([process, { key, read }]) => [[process, key] as const, ...cells(process, read(given('leased')))])) print(app, 'process', name, held);
}));
