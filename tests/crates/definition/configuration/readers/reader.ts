import { readFileSync } from 'node:fs';
import { inspect } from 'node:util';

type Values = Readonly<Record<string, string>>;

interface Bindings {
    readonly resources: (values?: Values) => object;
    readonly loadResources?: (url: string) => Promise<object>;
    readonly fixtures?: Readonly<Record<string, { readonly request: unknown }>>;
}

const [file = '', extension = '', ...apps] = process.argv.slice(2);
const rows = readFileSync(file, 'utf8').split('\n').map((line) => line.split('\t'));

const print = (...cells: readonly unknown[]): void => { console.log(cells.join('\t')); };

const show = (app: string, form: string, entry: string, value: unknown): void => {
    const cells = typeof value === 'object' && value !== null ? Object.entries(value).filter(([property]) => property !== 'role') : [['', value]];
    for (const [property, held] of cells) print(app, form, entry, property, held);
};

const report = async (app: string, form: string, entry: string, read: () => unknown): Promise<unknown> => {
    try {
        return await read();
    } catch (error) {
        if (!(error instanceof Error) || error.constructor !== Error) throw error;
        print(app, form, entry, 'refused', error.message);
        return undefined;
    }
};

await Promise.all(apps.map(async (app) => {
    const bindings = await import(`./${app}.${extension}`) as Bindings;
    const values = Object.fromEntries(rows.filter(([owner]) => owner === app).map(([, name = '', value = '']) => [name, value]));
    const whole = await report(app, 'whole', '', () =>
        app === 'server' ? bindings.resources() : bindings.loadResources?.(`data:application/json,${encodeURIComponent(JSON.stringify(values))}`) ?? bindings.resources(values));
    for (const [entry, value] of Object.entries(whole ?? {})) show(app, 'whole', entry, value);
    for (const form of whole === undefined ? [] : [JSON.stringify(whole), inspect(whole, { depth: null, breakLength: Infinity })]) print(app, 'printed', '', '', form);
    for (const [entry, { request }] of Object.entries(bindings.fixtures ?? {})) print(app, 'fixture', entry, '', JSON.stringify(request));
    const readers = Object.entries(bindings as unknown as Readonly<Record<string, (values: Values) => unknown>>).filter(([exported]) => exported.startsWith('get'));
    await Promise.all(readers.map(async ([exported, read]) => {
        const entry = exported.slice(3);
        const value = await report(app, 'alone', entry, () => read(values));
        if (value !== undefined) show(app, 'alone', entry, value);
    }));
}));
