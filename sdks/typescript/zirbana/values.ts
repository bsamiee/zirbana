/// <reference types="node" />

import { isAbsolute, relative, sep } from 'node:path';
import { fileURLToPath } from 'node:url';
import { getCallSites, inspect } from 'node:util';
import manifest from '#manifest' with { type: 'json' };

// --- [VALUES] --------------------------------------------------------------------------

export const version: string = manifest.version;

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

type Parent = { readonly kind: string; readonly field: string; readonly implied: string };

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

export const written = <Value extends object>(kind: string, value: Value, stated?: Omit<Declaration, 'kind' | 'site'>): Value =>
    Object.defineProperty(value, declaration, { value: { ...stated, kind, site: site() } satisfies Declaration });

export const compose = <Options extends object>(
    builder: string,
    given: ReadonlyArray<unknown>,
    lists: Rows<string>,
    singles: Rows<string>,
): Options => {
    const last = given.at(-1);
    const options = held(last) && !Array.isArray(last) && declared(last) === undefined ? last : undefined;
    const accepted: Rows<string> = { ...lists, ...singles };
    const groups = Object.groupBy(options === undefined ? given : given.slice(0, -1), (item) => {
        const field = accepted[declared(item)?.kind ?? ''];
        if (field === undefined) throw new TypeError(`${builder}() takes ${choices.format(Object.keys(accepted))} as its builder returns it, and was given ${inspect(item)}`);
        return field;
    });
    const single = ([kind, field]: readonly [string, string]) => {
        const [first, second] = groups[field] ?? [];
        if (second !== undefined) throw new TypeError(`${builder}() takes one ${kind}`);
        return first === undefined ? [] : [[field, first] as const];
    };
    return { ...options, ...groups, ...Object.fromEntries(Object.entries(singles).flatMap(single)) } as Options;
};

export const children = <const Entries extends Rows<object>>(parent: string, kind: string, shape: string, rows: Entries): { readonly [Key in keyof Entries]: Entries[Key] & Referenced } =>
    Object.fromEntries(Object.entries(rows).map(([key, row]) => [key, written(shape, { ...row }, { reference: `${parent}/${kind}:${key}` })])) as never;

export const sole = <Printed>(value: unknown, { kind, field, implied }: Parent): Printed => {
    const parent = declared(value);
    if (!held(value) || parent?.kind !== kind) return value as Printed;
    const rows = Object.entries(value[field] ?? {});
    if (rows.length > 1) throw new TypeError(`${parent.reference} has several ${field}. Choose ${choices.format(rows.map(([key]) => key))}`);
    return (rows[0]?.[1] ?? `${parent.reference}/${implied}`) as Printed;
};

export const linked = <Row>(rows: Rows<unknown>, tag: string, shape: string, child: string, parent: Parent): Rows<Row> =>
    Object.fromEntries(Object.entries(rows).map(([key, row]) => {
        const target: unknown = sole(row, parent);
        return [key, typeof target === 'string' || declared(target)?.kind === child ? written(shape, { [tag]: target }) : target];
    })) as Rows<Row>;

export const leading = <Options extends object>(field: string, given: ReadonlyArray<unknown>): Options => {
    const [first, options] = given;
    return { ...(given.length === 0 || held(first) ? first as object : { ...options as object, [field]: first }) } as Options;
};

export const without = <Value extends object, Key extends string>(value: Value, key: Key): Omit<Value, Key> =>
    Object.fromEntries(Object.entries(value).filter(([field]) => field !== key)) as Omit<Value, Key>;
