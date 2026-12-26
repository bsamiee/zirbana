/// <reference types="node" />

import { inspect } from 'node:util';

// --- [VALUES] --------------------------------------------------------------------------

export const declaration: unique symbol = Symbol.for('backend declaration');

// --- [TYPES] ---------------------------------------------------------------------------

export interface Declaration {
    readonly kind: string;
    readonly name: string;
    readonly reference: string | undefined;
    readonly rows?: ReadonlyMap<string | undefined, unknown>;
    readonly call?: Error;
}

export type Undeclared = { readonly [declaration]?: never };

export type Plain<Value> = Value extends { valueOf(): infer Primitive } ? Primitive : never;

type SettingValue<Value> = Value extends { readonly localSetting: { readonly value: infer Deployed } } ? Deployed : Value;

export type Keyed<Table, Row> = { readonly [Key in keyof Table as Extract<SettingValue<Table[Key]>, Row> extends never ? never : Key]?: Plain<Extract<SettingValue<Table[Key]>, Row>> };

type Interfaces = Readonly<Record<'process' | 'identityPublicClient' | 'identityConfidentialClient', string>>;

export type Fields<Properties extends Interfaces, Resource, Source> =
    Resource extends { readonly identity: { readonly callback: string } }
        ? Properties[Source extends { readonly files: unknown } ? 'identityPublicClient' : 'identityConfidentialClient']
    : Resource extends unknown ? keyof Resource extends keyof Properties ? Properties[keyof Resource] : Properties['process'] : never;

export type Scoped<Value, App, Properties extends Interfaces, Resources, Settings, Source> =
    | Exclude<Value, { readonly connectionField: unknown } | { readonly appSetting: unknown } | { readonly join: unknown }>
    | { readonly [declaration]: Declaration; readonly connectionField: { readonly app: App; readonly key: string; readonly field: Properties[keyof Properties] } }
    | { readonly [declaration]: Declaration; readonly appSetting: { readonly app: App; readonly key: string } }
    | { readonly connectionField: { [Key in keyof Resources]: { readonly app?: never; readonly key: Key; readonly field: Fields<Properties, Resources[Key], Source> } }[keyof Resources] }
    | { readonly appSetting: { readonly app?: never; readonly key: keyof Settings } }
    | { readonly join: { readonly parts: ReadonlyArray<Scoped<Value, App, Properties, Resources, Settings, Source>> } };

type Rows<Row> = Readonly<Record<string, Row>>;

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

const markDeclaration = (record: object, mark: Declaration): object => Object.defineProperty(record, declaration, { value: mark });

const selectChild = (value: unknown, { builder, field, kind, implied }: Child): unknown => {
    const parent = declared(value);
    if (parent?.kind !== builder) return value;
    const rows = Object.entries((value as Rows<object>)[field] ?? {});
    if (rows.length > 1) throw new TypeError(`${parent.name} has several ${field}. Choose ${choice(rows.map(([key]) => key))}`);
    return rows[0]?.[1] ?? `${parent.name}/${kind}:${implied}`;
};

const convertField = (value: unknown, { children, linked, sole, copied }: Partial<Conversion>, parent: string | undefined): unknown => {
    const source = copied && isRecord(value) ? value[copied.tag] : undefined;
    return sole ? selectChild(value, sole)
    : children ? mapped(value, (options, key) => {
        const reference = `${parent}/${children.kind}:${key}`;
        return isRecord(options) ? markDeclaration({ ...options }, { kind: children.row, name: reference, reference }) : options;
    })
    : linked ? mapped(value, (row) => {
        const target = selectChild(row, linked.child);
        return typeof target === 'string' || declared(target)?.kind === linked.child.row ? { [linked.tag]: target } : target;
    })
    : copied && isRecord(source) ? Object.fromEntries(Object.entries(source).filter(([key]) => !copied.dropped.includes(key)))
    : value;
};

const collectDeclarations = (builder: string, declarations: Rows<string | readonly [string]>, given: ReadonlyArray<unknown>) => {
    const rows = Map.groupBy(given, (item) => {
        const kind = declared(item)?.kind;
        if (kind === undefined ? isRecord(item) : kind in declarations) return kind;
        throw new TypeError(`${builder}() takes ${choice(Object.keys(declarations))} as its builder returns it, and was given ${shown(item)}`);
    });
    const fields = rows.entries().flatMap(([kind, items]): ReadonlyArray<readonly [string, unknown]> => {
        const field = kind === undefined ? undefined : declarations[kind];
        if (typeof field === 'string' && items.length > 1) throw new TypeError(`${builder}() takes one ${kind}`);
        return field === undefined ? items.flatMap((options) => Object.entries(options as object)) : [typeof field === 'string' ? [field, items[0]] : [field[0], items]];
    });
    return { rows, fields };
};

export const build = (call: Call, stated: ReadonlyArray<unknown>): unknown => {
    const { builder, kind, tag, leading, identity, shared, constants, declarations, converted: changes = {}, arguments: positional = [] } = call;
    const names = leading === undefined || isRecord(stated[0]) ? positional : [leading];
    const options = stated.slice(names.length);
    const { rows, fields } = declarations === undefined ? { rows: [], fields: Object.entries(options[0] ?? {}) } : collectDeclarations(builder, declarations, options);
    const argumentsByName = names.slice(0, stated.length).map((name, index) => [name, stated[index]] as const);
    const given: Rows<unknown> = { ...Object.fromEntries([...fields, ...argumentsByName]), ...constants };
    const address = ([field, prefix]: readonly [string, string]): string | undefined => (typeof given[field] === 'string' ? `${prefix}:${given[field]}` : undefined);
    const id = identity && address(identity);
    if (identity && id === undefined) throw new TypeError(`${builder}() takes its name as text, and was given ${shown(given[identity[0]])}`);
    const record = mapped({ ...given, ...identity && { [identity[0]]: id } }, (value, field) => convertField(value, changes[field] ?? {}, id)) as Rows<unknown>;
    const parts = Object.entries(changes).map(([field, { children, linked }]) => [children?.row ?? linked?.shape, record[field] ?? {}] as const);
    const reference = tag === undefined ? id : shared && address(shared);
    const mark = { kind, name: reference ?? `${builder}(...)`, reference, rows: new Map<string | undefined, unknown>([...rows, ...parts]), call: new Error(builder) };
    return markDeclaration(tag === undefined ? record : { [tag]: record }, mark);
};
