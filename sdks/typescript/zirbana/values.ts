/// <reference types="node" />

import { isAbsolute } from 'node:path';
import { fileURLToPath } from 'node:url';
import { getCallSites, inspect } from 'node:util';
import manifest from '#manifest' with { type: 'json' };

// --- [VALUES] --------------------------------------------------------------------------

export const declaration: unique symbol = Symbol.for(`${manifest.name}.declaration`);

const home = new URL('.', import.meta.url).href;

const choices = new Intl.ListFormat('en', { type: 'disjunction' });

// --- [TYPES] ---------------------------------------------------------------------------

export interface Declaration {
    readonly kind: string;
    readonly reference?: string | undefined;
    readonly collections: ReadonlyArray<string>;
    readonly site?: readonly [file: string, line: number] | undefined;
}

export type Undeclared = { readonly [declaration]?: never };

export type Keyed<Rows, Row> = { readonly [Key in keyof Rows]?: Row & (Rows[Key] extends Row & { valueOf(): infer Plain } ? Plain : unknown) };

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

// --- [READING]

export const isRecord = (value: unknown): value is Rows<unknown> => ['[object Object]', '[object Module]'].includes(Object.prototype.toString.call(value));

export const mapped = (rows: unknown, change: (row: unknown, key: string | number) => unknown): unknown =>
    Array.isArray(rows) ? Array.from(rows, change) : isRecord(rows) ? Object.fromEntries(Object.entries(rows).map(([key, row]) => [key, change(row, key)])) : rows;

export const declared = (value: unknown): Declaration | undefined => (value as { readonly [declaration]?: Declaration } | null | undefined)?.[declaration];

export const shown = (value: unknown): string =>
    declared(value)?.reference ?? declared(value)?.kind ?? (typeof value === 'function' ? `the uncalled \`${value.name}\`` : inspect(value, { depth: -1 }));

// --- [AUTHORSHIP]

const isAuthored = (script: string): boolean => (script.startsWith('file:') || isAbsolute(script)) && !script.startsWith(home);

export const authored = (trace: string): string =>
    trace.replaceAll(/\n {4,}at .*(?::\d+:\d+|<anonymous>|index \d+)\)?(?= \{$|$)/gmu, (frame) => (isAuthored(/(?:file:|(?<=[ (])\/).*/u.exec(frame)?.[0] ?? '') ? frame : ''));

const misuse = (message: string): TypeError => {
    const error = new TypeError(message);
    Error.captureStackTrace(error, build);
    return Object.assign(error, { stack: authored(`${error.stack}`) });
};

// --- [BUILDING]

const composed = ({ builder, declarations = {} }: Call, given: ReadonlyArray<unknown>): object => {
    const rows = Map.groupBy(given, (item) => {
        const kind = declared(item)?.kind;
        if (kind === undefined ? isRecord(item) : kind in declarations) return kind;
        throw misuse(`${builder}() takes ${choices.format(Object.keys(declarations))} as its builder returns it, and was given ${shown(item)}`);
    });
    const placed = Object.entries(declarations).flatMap(([kind, field]) => {
        const items = rows.get(kind) ?? [];
        if (typeof field === 'string' && items.length > 1) throw misuse(`${builder}() takes one ${kind}`);
        return items.length === 0 ? [] : [typeof field === 'string' ? [field, items[0]] : [field[0], items]];
    });
    return Object.assign({}, ...rows.get(undefined) ?? [], Object.fromEntries(placed));
};

const part = (record: object, kind: string, reference?: string): object => ({ ...record, [declaration]: { kind, reference, collections: [] } satisfies Declaration });

const sole = (value: unknown, { builder, field, kind, implied }: Child): unknown => {
    const parent = declared(value);
    if (parent?.kind !== builder) return value;
    const rows = Object.entries((value as Rows<object>)[field] ?? {});
    if (rows.length > 1) throw misuse(`${parent.reference} has several ${field}. Choose ${choices.format(rows.map(([key]) => key))}`);
    return rows[0]?.[1] ?? `${parent.reference}/${kind}:${implied}`;
};

const linked = (value: unknown, tag: string, shape: string, child: Child): unknown => {
    const target = sole(value, child);
    return typeof target === 'string' || declared(target)?.kind === child.row ? part({ [tag]: target }, shape) : target;
};

const converted = (value: unknown, conversion: Conversion, parent: string | undefined): unknown =>
    'sole' in conversion ? sole(value, conversion.sole)
    : 'linked' in conversion ? mapped(value, (row) => linked(row, conversion.linked.tag, conversion.linked.shape, conversion.linked.child))
    : 'children' in conversion ? mapped(value, (row, key) => (isRecord(row) ? part(row, conversion.children.row, `${parent}/${conversion.children.kind}:${key}`) : row))
    : isRecord(value) && isRecord(value[conversion.copied.tag]) ?
        Object.fromEntries(Object.entries(value[conversion.copied.tag] as object).filter(([key]) => !conversion.copied.dropped.includes(key)))
    :   value;

export const build = (call: Call, stated: ReadonlyArray<unknown>): unknown => {
    const { kind, tag, leading, identity, shared, declarations, constants, arguments: positional = [], converted: changes = {} } = call;
    const names = leading !== undefined && stated.length > 0 && !isRecord(stated[0]) ? [leading] : positional;
    const options = stated.slice(names.length);
    const given: Rows<unknown> = {
        ...(declarations === undefined ? options[0] as object : composed(call, options)),
        ...Object.fromEntries(names.slice(0, stated.length).map((name, index) => [name, stated[index]])),
        ...constants,
    };
    const address = ([field, prefix]: readonly [string, string]): string | undefined => (typeof given[field] === 'string' ? `${prefix}:${given[field]}` : undefined);
    const id = identity && address(identity);
    const record = mapped(given, (value, field) => {
        const change = changes[field];
        return field === identity?.[0] ? id ?? value : change === undefined ? value : converted(value, change, id);
    }) as object;
    const lists = Object.values(declarations ?? {}).filter((field) => typeof field !== 'string').flat();
    const maps = Object.entries(changes).filter(([, change]) => 'children' in change || 'linked' in change).map(([field]) => field);
    const frame = getCallSites({ sourceMap: true }).find(({ scriptName }) => isAuthored(scriptName));
    return {
        ...(tag === undefined ? record : { [tag]: record }),
        [declaration]: {
            kind,
            reference: tag === undefined ? id : shared && address(shared),
            collections: [...lists, ...maps],
            site: frame && [frame.scriptName.startsWith('file:') ? fileURLToPath(frame.scriptName) : frame.scriptName, frame.lineNumber],
        } satisfies Declaration,
    };
};
