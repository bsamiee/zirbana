/// <reference types="node" />

import { inspect } from 'node:util';

// --- [VALUES] --------------------------------------------------------------------------

export const declaration: unique symbol = Symbol.for('backend declaration');

export const home: unique symbol = Symbol.for('backend declaration home');

// --- [TYPES] ---------------------------------------------------------------------------

export interface Declaration {
    readonly kind: string;
    readonly name: string;
    readonly reference: string | undefined;
    readonly rows?: ReadonlyMap<string | undefined, unknown>;
    readonly call?: Error;
}

export type Undeclared = { readonly [declaration]?: never };

export type Keyed<Table, Row> = { readonly [Key in keyof Table as Extract<Table[Key], Row> extends never ? never : Key]?: Extract<Table[Key], Row> extends { valueOf(): infer Plain } ? Plain : never };

type Rows<Row> = { readonly [key: string]: Row };

type Child = Readonly<Record<'kind' | 'implied' | 'field' | 'row' | 'builder', string>>;

interface Conversion {
    readonly children: Child;
    readonly linked: { readonly tag: string; readonly shape: string; readonly child: Child };
    readonly sole: Child;
    readonly copied: { readonly tag: string; readonly dropped: ReadonlyArray<string> };
}

interface Call {
    readonly builder: string;
    readonly kind: string;
    readonly tag?: string;
    readonly arguments?: ReadonlyArray<string>;
    readonly leading?: string;
    readonly identity?: readonly [field: string, kind: string];
    readonly shared?: readonly [field: string, kind: string];
    readonly constants?: Rows<string>;
    readonly declarations?: Rows<string | readonly [string]>;
    readonly converted?: Rows<Partial<Conversion>>;
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [READING]

export const isRecord = (value: unknown): value is Rows<unknown> => ['[object Object]', '[object Module]'].includes(Object.prototype.toString.call(value));

export const mapped = (rows: unknown, change: (row: unknown, key: string | number) => unknown): unknown =>
    Array.isArray(rows) ? Array.from(rows, change)
    : isRecord(rows) ? Object.fromEntries(Object.entries(rows).map(([key, row]) => [key, change(row, key)] as const))
    : rows;

export const declared = (value: unknown): Declaration | undefined => (value as { readonly [declaration]?: Declaration } | null | undefined)?.[declaration];

export const shown = (value: unknown): string => declared(value)?.name ?? (typeof value === 'function' ? `the uncalled \`${value.name}\`` : inspect(value, { depth: -1 }));

const choice = (words: Iterable<string>): string => new Intl.ListFormat('en', { type: 'disjunction' }).format(words);

// --- [BUILDING]

const misuse = (message: string): TypeError => Object.defineProperty(new TypeError(message), home, { value: new URL('.', import.meta.url).href });

const marked = (record: object, mark: Declaration): object => Object.defineProperty(record, declaration, { value: mark });

const sole = (value: unknown, { builder, field, kind, implied }: Child): unknown => {
    const parent = declared(value);
    if (parent?.kind !== builder) return value;
    const rows = Object.entries((value as Rows<object>)[field] ?? {});
    if (rows.length > 1) throw misuse(`${parent.name} has several ${field}. Choose ${choice(rows.map(([key]) => key))}`);
    return rows[0]?.[1] ?? `${parent.name}/${kind}:${implied}`;
};

const conversions: { readonly [Form in keyof Conversion]: (value: unknown, stated: Conversion[Form], parent: string | undefined) => unknown } = {
    sole,
    children: (rows, { kind, row }, parent) =>
        mapped(rows, (options, key) => {
            const reference = `${parent}/${kind}:${key}`;
            return isRecord(options) ? marked({ ...options }, { kind: row, name: reference, reference }) : options;
        }),
    linked: (rows, { tag, child }) =>
        mapped(rows, (row) => {
            const target = sole(row, child);
            return typeof target === 'string' || declared(target)?.kind === child.row ? { [tag]: target } : target;
        }),
    copied: (value, { tag, dropped }) => {
        const record = isRecord(value) ? value[tag] : undefined;
        return isRecord(record) ? Object.fromEntries(Object.entries(record).filter(([key]) => !dropped.includes(key))) : value;
    },
};

const converted = (value: unknown, conversion: Partial<Conversion>, parent: string | undefined): unknown => {
    const [form] = Object.keys(conversion) as [keyof Conversion];
    return conversions[form](value, conversion[form] as never, parent);
};

const composed = (builder: string, declarations: Rows<string | readonly [string]>, given: ReadonlyArray<unknown>) => {
    const rows = Map.groupBy(given, (item) => {
        const kind = declared(item)?.kind;
        if (kind === undefined ? isRecord(item) : kind in declarations) return kind;
        throw misuse(`${builder}() takes ${choice(Object.keys(declarations))} as its builder returns it, and was given ${shown(item)}`);
    });
    const fields = rows.entries().flatMap(([kind, items]): ReadonlyArray<readonly [string, unknown]> => {
        const field = kind === undefined ? undefined : declarations[kind];
        if (typeof field === 'string' && items.length > 1) throw misuse(`${builder}() takes one ${kind}`);
        return field === undefined ? items.flatMap((options) => Object.entries(options as object)) : [typeof field === 'string' ? [field, items[0]] : [field[0], items]];
    });
    return { rows, fields };
};

export const build = (call: Call, stated: ReadonlyArray<unknown>): unknown => {
    const { builder, kind, tag, leading, identity, shared, constants, declarations, converted: changes = {}, arguments: positional = [] } = call;
    const names = leading === undefined || isRecord(stated[0]) ? positional : [leading];
    const options = stated.slice(names.length);
    const { rows, fields } = declarations === undefined ? { rows: [], fields: Object.entries(options[0] ?? {}) } : composed(builder, declarations, options);
    const given: Rows<unknown> = { ...Object.fromEntries([...fields, ...names.slice(0, stated.length).map((name, index) => [name, stated[index]] as const)]), ...constants };
    const address = ([field, prefix]: readonly [string, string]): string | undefined => (typeof given[field] === 'string' ? `${prefix}:${given[field]}` : undefined);
    const id = identity && address(identity);
    if (identity && id === undefined) throw misuse(`${builder}() takes its name as text, and was given ${shown(given[identity[0]])}`);
    const record = mapped({ ...given, ...identity && { [identity[0]]: id } }, (value, field) => {
        const change = changes[field];
        return change === undefined ? value : converted(value, change, id);
    }) as Rows<unknown>;
    const parts = Object.entries(changes).map(([field, { children, linked }]) => [children?.row ?? linked?.shape, record[field] ?? {}] as const);
    const reference = tag === undefined ? id : shared && address(shared);
    const mark = { kind, name: reference ?? `${builder}(...)`, reference, rows: new Map<string | undefined, unknown>([...rows, ...parts]), call: new Error(builder) };
    return marked(tag === undefined ? record : { [tag]: record }, mark);
};
