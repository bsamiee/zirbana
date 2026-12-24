/// <reference types="node" />

import { isAbsolute, relative, sep } from 'node:path';
import { fileURLToPath } from 'node:url';
import { getCallSites, inspect } from 'node:util';
import manifest from '#manifest' with { type: 'json' };

// --- [VALUES] --------------------------------------------------------------------------

export const version: string = manifest.version;

export const reference: unique symbol = Symbol('reference');

export const position: unique symbol = Symbol.for(`${manifest.name}.position`);
const declaration = Symbol('declaration');

const alternatives = new Intl.ListFormat('en', { type: 'disjunction' });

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

// --- [OPERATIONS] ----------------------------------------------------------------------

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
    const id: unknown = held(value) && position in value ? Reflect.get(value, 'id') : undefined;
    return typeof id === 'string' && id.startsWith(`${word}:`) ? id : undefined;
};

export function written<Value>(value: Value, role?: string | { readonly field: string; readonly implied: object }): Value {
    if (!held(value)) return value;
    const site = getCallSites({ sourceMap: true }).values().map(({ scriptName, lineNumber }) => [
        scriptName.startsWith('file:') ? fileURLToPath(scriptName) : scriptName,
        lineNumber,
    ] as const).find(([file, line]) => {
        const path = relative(import.meta.dirname, file);
        return line > 0 && isAbsolute(file) && (isAbsolute(path) || path.startsWith(`..${sep}`));
    });
    Object.defineProperty(value, position, { value: site });
    if (role === undefined) return value;
    if (typeof role === 'string') return Object.defineProperty(value, declaration, { value: role });
    const { field, implied } = role;
    return Object.defineProperty(value, reference, {
        get() {
            const rows = value[field];
            const entries = held(rows) ? Object.entries(rows) : [];
            if (entries.length > 1) throw new TypeError(`${value['id']} has multiple ${field}. Choose ${alternatives.format(entries.map(([name]) => name))}`);
            const selected = entries.at(0)?.[1];
            return held(selected) && reference in selected ? selected[reference] : implied;
        },
    });
}

export function distinct<Word extends string>(word: Word): Distinct<Word> {
    return new Object(word) as Distinct<Word>;
}

export function named<Word extends string>(word: Word, name: string, builder: string, part: string): `${Word}:${string}` {
    if (typeof name !== 'string') throw refused(builder, part, 'text', name);
    return `${word}:${name}`;
}

export function compose<Options extends object>(declarations: readonly unknown[], fields: Readonly<Record<string, string>>, builder: string): Options {
    const last = declarations.at(-1);
    const options = held(last) && !Array.isArray(last) && !(position in last) && !('id' in last) ? last : undefined;
    const misplaced = Object.values(fields).find((field) => options && Object.hasOwn(options, field));
    if (misplaced) throw new TypeError(`${builder}() takes ${misplaced} as positional declarations`);
    const groups = Object.groupBy(options ? declarations.slice(0, -1) : declarations, (item) => {
        const kind = held(item) && declaration in item ? item[declaration] : undefined;
        const match = Object.entries(fields).find(([word]) => kind === word || identity(item, word));
        if (!match) throw refused(builder, 'declarations', alternatives.format(Object.keys(fields)), item);
        return match[1];
    });
    const entries = Object.entries(groups).map(([field, items]) => {
        const first = items?.[0];
        if (!held(first) || !(declaration in first)) return [field, items];
        if (items?.length !== 1) throw new TypeError(`${builder}() takes one ${field} declaration`);
        return [field, first];
    });
    return { ...options, ...Object.fromEntries(entries) };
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

export function shared<Value extends object>(value: Value, tag: keyof Value, omit: string): Value {
    const fields = value[tag];
    if (!held(fields) || !Object.hasOwn(fields, omit)) return value;
    const copied = { ...value, [tag]: Object.fromEntries(Object.entries(fields).filter(([key]) => key !== omit)) };
    return position in value ? Object.defineProperty(copied, position, { value: value[position] }) : copied;
}

export function keyed<Value>(value: Value, keys: { readonly [key: string]: unknown } | undefined, paths: ReadonlyArray<ReadonlyArray<string | null>>): Value {
    const holders = Map.groupBy(Object.entries(keys ?? {}), ([, kept]) => kept);
    const resolved = (leaf: unknown): unknown => {
        if (!held(leaf)) return leaf;
        const [only, ...others] = holders.get(leaf) ?? [];
        if (!only) throw new TypeError('The referenced value must be declared on this app');
        if (others.length) throw new TypeError(`The referenced value has multiple names on this app. Specify ${alternatives.format([only, ...others].map(([key]) => key))}`);
        return only[0];
    };
    const at = (node: unknown, [step, ...rest]: ReadonlyArray<string | null>): unknown => {
        if (step === undefined) return resolved(node);
        if (!held(node) || Array.isArray(node)) return node;
        if (step === null) return Object.fromEntries(Object.entries(node).map(([key, item]) => [key, at(item, rest)]));
        if (!(step in node)) return node;
        const copied = { ...node, [step]: at(Reflect.get(node, step), rest) };
        return position in node ? Object.defineProperty(copied, position, { value: Reflect.get(node, position) }) : copied;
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
    const tagged = held(value) && position in value && tags.some((tag) => tag in value) ? value : undefined;
    const found = attached ?? identified ?? uncalled ?? worded ?? tagged;
    if (found === undefined) throw refused(builder, field, wanted(accepted), value);
    return found as Printed;
}
