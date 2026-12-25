import { join } from 'node:path';
import { argv, cwd, env, stdout } from 'node:process';
import { inspect } from 'node:util';

type Values = Readonly<Record<string, string | undefined>>;

interface Bindings {
    readonly resources: (values?: Values) => object;
    readonly loadResources?: (url: string) => Promise<object>;
    readonly fixtures?: Readonly<Record<string, { readonly request: unknown }>>;
}

const print = (...cells: readonly unknown[]): void => { stdout.write(`${cells.map(String).join('\u001F')}\u001E`); };

const cells = (name: string, held: unknown): readonly (readonly [string, unknown])[] =>
    typeof held === 'object' && held !== null
        ? Object.entries(held).filter(([property]) => property !== 'role').flatMap(([property, value]) => cells(name + property, value))
        : [[name, held]];

const report = async (app: string, form: string, entry: string, read: () => unknown): Promise<void> => {
    try {
        const found = await read();
        for (const [name, held] of cells(entry, found)) print(app, form, name, held);
        const logged = typeof found === 'object' ? [JSON.stringify(found), inspect(found, { depth: null })] : [];
        for (const text of logged) print(app, 'printed', entry, text);
    } catch (error) {
        if (!(error instanceof Error) || error.constructor !== Error) throw error;
        print(app, `${form} refused`, entry, error.message);
    }
};

const [extension = '', ...apps] = argv.slice(2);
await Promise.all(apps.map(async (app) => {
    const bindings = await import(join(cwd(), `${app}.${extension}`)) as Bindings;
    const given = Object.entries(env).filter(([name]) => name.startsWith(`${app}/`)).map(([name, text]) => [name.slice(app.length + 1), text]);
    const values = app === 'server' ? undefined : Object.fromEntries(given) as Values;
    await report(app, 'whole', '', () => bindings.loadResources?.(`data:application/json,${encodeURIComponent(JSON.stringify(values))}`) ?? bindings.resources(values));
    const readers = Object.entries(bindings as unknown as Readonly<Record<string, (values?: Values) => unknown>>).filter(([exported]) => exported.startsWith('get'));
    await Promise.all(readers.map(([exported, read]) => report(app, 'alone', exported.slice(3), () => read(values))));
    for (const [entry, { request }] of Object.entries(bindings.fixtures ?? {})) print(app, 'fixture', entry, JSON.stringify(request));
}));
