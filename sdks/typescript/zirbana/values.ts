/// <reference types="node" />

import { isAbsolute, relative, sep } from 'node:path';
import { fileURLToPath } from 'node:url';
import { getCallSites, inspect } from 'node:util';
import manifest from '#manifest' with { type: 'json' };

// --- [VALUES] --------------------------------------------------------------------------

export const declaration: unique symbol = Symbol.for(`${manifest.name}.declaration`);

const choices = new Intl.ListFormat('en', { type: 'disjunction' });

// --- [TYPES] ---------------------------------------------------------------------------

export interface Declaration {
    readonly kind: string;
    readonly reference?: string | undefined;
    readonly collections?: ReadonlyArray<string>;
    readonly site?: readonly [file: string, line: number] | undefined;
}

export type Referenced = { readonly [declaration]: { readonly reference: string } };

type Rows<Row> = { readonly [key: string]: Row };

interface Child {
    readonly kind: string;
    readonly implied: string;
    readonly field: string;
    readonly row: string;
    readonly builder: string;
}

type Conversion =
    | { readonly children: Child }
    | { readonly linked: { readonly tag: string; readonly shape: string; readonly child: Child } }
    | { readonly sole: Child }
    | { readonly copied: { readonly tag: string; readonly dropped: ReadonlyArray<string> } };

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
    readonly converted?: Rows<Conversion>;
}

// --- [OPERATIONS] ----------------------------------------------------------------------

export const held = (value: unknown): value is { readonly [key: string]: unknown } => typeof value === 'object' && value !== null;

export const declared = (value: unknown): Declaration | undefined => (held(value) ? (value as { readonly [declaration]?: Declaration })[declaration] : undefined);

const site = (): Declaration['site'] =>
    getCallSites({ sourceMap: true }).values().map(({ scriptName, lineNumber }) => [
        scriptName.startsWith('file:') ? fileURLToPath(scriptName) : scriptName,
        lineNumber,
    ] as const).find(([file, line]) => {
        const path = relative(import.meta.dirname, file);
        return line > 0 && isAbsolute(file) && (isAbsolute(path) || path.startsWith(`..${sep}`));
    });

const written = (kind: string, record: object, reference?: string): object =>
    Object.defineProperty(record, declaration, { value: { kind, reference, site: site() } satisfies Declaration });

const compose = ({ builder, declarations = {} }: Call, given: ReadonlyArray<unknown>): object => {
    const last = given.at(-1);
    const options = held(last) && !Array.isArray(last) && declared(last) === undefined ? last : undefined;
    const rows = Object.groupBy(options === undefined ? given : given.slice(0, -1), (item) => {
        const kind = declared(item)?.kind;
        if (kind !== undefined && kind in declarations) return kind;
        throw new TypeError(`${builder}() takes ${choices.format(Object.keys(declarations))} as its builder returns it, and was given ${inspect(item)}`);
    });
    const placed = Object.entries(declarations).flatMap(([kind, field]) => {
        const [first, ...rest] = rows[kind] ?? [];
        if (typeof field === 'string' && rest.length > 0) throw new TypeError(`${builder}() takes one ${kind}`);
        return first === undefined ? [] : [typeof field === 'string' ? [field, first] : [field[0], [first, ...rest]]];
    });
    return { ...options, ...Object.fromEntries(placed) };
};

const sole = (value: unknown, { builder, field, kind, implied }: Child): unknown => {
    const parent = declared(value);
    if (!held(value) || parent?.kind !== builder) return value;
    const rows = Object.entries(value[field] ?? {});
    if (rows.length > 1) throw new TypeError(`${parent.reference} has several ${field}. Choose ${choices.format(rows.map(([key]) => key))}`);
    return rows[0]?.[1] ?? `${parent.reference}/${kind}:${implied}`;
};

const mapped = (rows: unknown, change: (row: unknown, key: string) => unknown): object =>
    Object.fromEntries(Object.entries(rows as object).map(([key, row]) => [key, change(row, key)]));

const converted = (value: unknown, conversion: Conversion, parent: string | undefined): unknown => {
    if ('sole' in conversion) return sole(value, conversion.sole);
    if ('copied' in conversion) {
        const { tag, dropped } = conversion.copied;
        return Object.fromEntries(Object.entries((value as Rows<object>)[tag] ?? {}).filter(([key]) => !dropped.includes(key)));
    }
    if ('children' in conversion) {
        const { kind, row: shape } = conversion.children;
        return mapped(value, (row, key) => written(shape, { ...row as object }, `${parent}/${kind}:${key}`));
    }
    const { tag, shape, child } = conversion.linked;
    return mapped(value, (row) => {
        const target = sole(row, child);
        return typeof target === 'string' || declared(target)?.kind === child.row ? written(shape, { [tag]: target }) : target;
    });
};

export const build = (call: Call, stated: ReadonlyArray<unknown>): unknown => {
    const { kind, tag, leading, identity, shared, declarations, constants, arguments: required = [], converted: changes = {} } = call;
    const names = leading !== undefined && stated.length > 0 && !held(stated[0]) ? [leading] : required;
    const options = declarations === undefined ? stated[names.length] : compose(call, stated.slice(names.length));
    const given: Rows<unknown> = { ...options as object, ...Object.fromEntries(names.slice(0, stated.length).map((name, index) => [name, stated[index]])), ...constants };
    const id = identity && `${identity[1]}:${given[identity[0]]}`;
    const changed = Object.entries(changes).filter(([field]) => given[field] !== undefined).map(([field, conversion]) => [field, converted(given[field], conversion, id)]);
    const record = { ...given, ...(identity && { [identity[0]]: id }), ...Object.fromEntries(changed) };
    const lists = Object.values(declarations ?? {}).flatMap((field) => typeof field === 'string' ? [] : field);
    const maps = Object.entries(changes).flatMap(([field, conversion]) => 'children' in conversion || 'linked' in conversion ? [field] : []);
    const value: Declaration = {
        kind,
        reference: tag === undefined ? id : shared && shared[0] in given ? `${shared[1]}:${given[shared[0]]}` : undefined,
        collections: [...lists, ...maps],
        site: site(),
    };
    return Object.defineProperty(tag === undefined ? record : { [tag]: record }, declaration, { value });
};
