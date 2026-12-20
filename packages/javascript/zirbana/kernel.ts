import { createRequire } from 'node:module';
import { isAbsolute, relative, sep } from 'node:path';
import { fileURLToPath } from 'node:url';
import { getCallSites, inspect } from 'node:util';

// --- [TYPES] ---------------------------------------------------------------------------

declare const spoken: unique symbol;

export type Distinct<Word extends string> = String & { readonly [spoken]: Word };

export type Attached<Rows, Reference> = {
    readonly [Key in keyof Rows]: Rows[Key] & { readonly [reference]: Reference };
};

type Accepted = {
    readonly kinds?: ReadonlyArray<string>;
    readonly rows?: boolean;
    readonly builders?: ReadonlyArray<readonly [builder: (...taken: never) => unknown, word: string]>;
    readonly words?: ReadonlyArray<string>;
    readonly tags?: ReadonlyArray<string>;
    readonly each?: Accepted;
};

// --- [CONSTANTS] -----------------------------------------------------------------------

const manifest: { readonly name: string; readonly version: string } = createRequire(import.meta.url)('#manifest');

export const version: string = manifest.version;

export const reference: unique symbol = Symbol('reference');

export const called: unique symbol = Symbol.for(`${manifest.name}.called`);

const packageDirectory = fileURLToPath(new URL('.', import.meta.url));

const alternatives = new Intl.ListFormat('en', { type: 'disjunction' });

const hiding = Object.defineProperty({}, 'toJSON', {
    value(this: object): object {
        return Object.fromEntries(
            Object.entries(Object.getOwnPropertyDescriptors(this)).map(([key, field]) => [
                key,
                field.get === undefined ? field.value : '<hidden>',
            ]),
        );
    },
});

// --- [OPERATIONS] ----------------------------------------------------------------------

export const executable = (): string =>
    fileURLToPath(import.meta.resolve(`@${manifest.name}/cli-${process.platform}-${process.arch}/${manifest.name}`));

export const sealed = <const Fields extends object>(fields: Fields, secret: ReadonlyArray<keyof Fields>): Fields => {
    Reflect.setPrototypeOf(
        Object.defineProperties(
            fields,
            Object.fromEntries(
                secret.map((key) => {
                    const value = fields[key];
                    return [key, { get: () => value, enumerable: true }];
                }),
            ),
        ),
        hiding,
    );
    return fields;
};

export const held = (value: unknown): value is { readonly [key: string]: unknown } => typeof value === 'object' && value !== null;

const refused = (builder: string, field: string, wanted: string, value: unknown): TypeError => new TypeError(`${builder}(): \`${field}\` takes ${wanted}, and was given ${inspect(value)}`);

const wanted = ({ kinds = [], rows = false, builders = [], words = [], tags = [], each }: Accepted): string => {
    const grouped = (listed: ReadonlyArray<string>, how: string): ReadonlyArray<string> => (listed.length === 0 ? [] : [`${alternatives.format(listed)} ${how}`]);
    return alternatives.format([
        ...grouped(kinds, 'as a builder returned it'),
        ...(rows ? ['a row as a builder returned it'] : []),
        ...grouped(builders.map(([taken]) => taken.name), 'uncalled'),
        ...words.map((word) => `\`${word}\``),
        ...tags.map((tag) => `a record under \`${tag}\` as a builder returned it`),
        ...(each === undefined ? [] : [`a list, each ${wanted(each)}`]),
    ]);
};

const identity = (value: unknown, word: string): string | undefined => {
    const id: unknown = held(value) && called in value ? Reflect.get(value, 'id') : undefined;
    return typeof id === 'string' && id.startsWith(`${word}:`) ? id : undefined;
};

export function written<Value>(value: Value): Value {
    if (!held(value)) return value;
    const site = getCallSites({ sourceMap: true }).values().map(({ scriptName, lineNumber }) => [
        scriptName.startsWith('file:') ? fileURLToPath(scriptName) : scriptName,
        lineNumber,
    ] as const).find(([file, line]) => isAbsolute(file) && relative(packageDirectory, file).split(sep, 1)[0] === '..' && line > 0);
    return Object.defineProperty(value, called, { value: site });
}

export function distinct<Word extends string>(word: Word): Distinct<Word> {
    return new Object(word) as Distinct<Word>;
}

export function named<Word extends string>(word: Word, name: string, builder: string, part: string): `${Word}:${string}` {
    if (typeof name !== 'string') throw refused(builder, part, 'text', name);
    return `${word}:${name}`;
}

export function attach<Rows extends { readonly [key: string]: object }, Reference>(
    rows: Rows,
    of: (key: string) => Reference,
    builder: string,
    field: string,
): Attached<Rows, Reference> {
    if (!held(rows) || Array.isArray(rows)) throw refused(builder, field, 'a map of rows', rows);
    const attached = Object.entries(rows).map(([key, row]: readonly [string, unknown]) => {
        if (!held(row) || Array.isArray(row)) throw refused(builder, `${field}.${key}`, 'a row', row);
        return [key, Object.defineProperty({ ...row }, reference, { value: of(key) })] as const;
    });
    return Object.fromEntries(attached) as Attached<Rows, Reference>;
}

export function project<Wire>(
    values: Readonly<Record<string, Wire | { readonly [reference]: Wire }>>,
): Readonly<Record<string, Wire>> {
    return Object.fromEntries(Object.entries(values).map(([key, value]) => [
        key,
        held(value) && reference in value ? value[reference] : value,
    ]));
}

export function keyed<Value>(value: Value, keys: { readonly [key: string]: unknown } | undefined, paths: ReadonlyArray<ReadonlyArray<string | null>>): Value {
    const holders = Map.groupBy(Object.entries(keys ?? {}), ([, kept]) => kept);
    const resolved = (leaf: unknown): unknown => {
        const [only, ...more] = held(leaf) ? (holders.get(leaf) ?? []) : [];
        return only !== undefined && more.length === 0 ? only[0] : leaf;
    };
    const at = (node: unknown, [step, ...rest]: ReadonlyArray<string | null>): unknown => {
        if (step === undefined) return resolved(node);
        if (!held(node) || Array.isArray(node)) return node;
        if (step === null) return Object.fromEntries(Object.entries(node).map(([key, item]) => [key, at(item, rest)]));
        if (!(step in node)) return node;
        const copied = { ...node, [step]: at(Reflect.get(node, step), rest) };
        return called in node ? Object.defineProperty(copied, called, { value: Reflect.get(node, called) }) : copied;
    };
    return paths.reduce<unknown>((node, path) => at(node, path), value) as Value;
}

export function refer<Printed>(value: unknown, accepted: Accepted, builder: string, field: string): Printed {
    const { kinds = [], rows = false, builders = [], words = [], tags = [], each } = accepted;
    if (Array.isArray(value) && each !== undefined) return value.map((item: unknown) => refer<unknown>(item, each, builder, field)) as Printed;
    const attached: unknown = rows && held(value) && reference in value ? Reflect.get(value, reference) : undefined;
    const identified = kinds.values().map((word) => identity(value, word)).find((id) => id !== undefined);
    const uncalled = builders.find(([taken]) => taken === value)?.[1];
    const worded = typeof value === 'string' && words.includes(value) ? value : undefined;
    const tagged = held(value) && called in value && tags.some((tag) => tag in value) ? value : undefined;
    const found = attached ?? identified ?? uncalled ?? worded ?? tagged;
    if (found === undefined) throw refused(builder, field, wanted(accepted), value);
    return found as Printed;
}
