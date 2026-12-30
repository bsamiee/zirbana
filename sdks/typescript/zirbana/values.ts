/// <reference types="node" />

import { inspect } from 'node:util';

// --- [VALUES] --------------------------------------------------------------------------

const declaration: unique symbol = Symbol.for('backend declaration');

/** Key of what a type says about a value and no value has. */
declare const phantom: unique symbol;

// --- [TYPES] ---------------------------------------------------------------------------

interface Literals {
    readonly flag: boolean;
    readonly integer: number;
    readonly port: number;
    readonly secret: never;
    readonly text: string;
}

type Encoding = keyof Literals;

type Public = Exclude<Encoding, 'secret'>;

/** Value that a setting of an app can hold. */
interface Entry<Type extends Encoding> {
    readonly [phantom]: { readonly encoding: Type; readonly role: 'entry' | 'output' | 'setting' };
}

/** Value a program receives once it runs, such as a field of a declared object. */
interface Output<Type extends Encoding> extends Entry<Type> {
    readonly [phantom]: { readonly encoding: Type; readonly role: 'output' | 'setting' };
}

/** Value of an app under a key, which other values can use. */
interface Setting<Type extends Encoding = Encoding> extends Output<Type> {
    readonly [phantom]: { readonly encoding: Type; readonly role: 'setting' };
}

type EncodingOf<Value> =
    Value extends Entry<infer Type> ? Type
    : Value extends string ? 'text'
    : Value extends number ? 'integer'
    : Value extends boolean ? 'flag'
    : never;

type Compatible<Type extends Encoding> =
    Type extends 'secret' | 'text' ? 'secret' | 'text'
    : Type extends 'integer' | 'port' ? 'integer' | 'port'
    : Type;

/** Kind of the object at an address, such as `database` for `app:api/database:db`. */
type KindOf<Address extends string> =
    Address extends `${string}/${infer Below}` ? KindOf<Below>
    : Address extends `${infer Kind}:${string}` ? Kind
    : never;

/** Encodings of the object at an address, or of any object where the type does not say which one it is. */
type EncodingsAt<Encodings extends { readonly any: unknown; readonly kinds: unknown }, Address extends string> =
    [KindOf<Address> & keyof Encodings['kinds']] extends [never] ? Encodings['any'] : Encodings['kinds'][KindOf<Address> & keyof Encodings['kinds']];

/** Encoding of a value made of others: secret once one of them is, and open while the engine alone knows it. */
type Combined<Type extends Encoding> = 0 extends Type & 1 ? Type : 'secret' extends Type ? 'secret' : Type;

/** Value made of others. With a secret without a name in them, the key that holds it has to name it. */
type Derived<Given> = [Exclude<Given, Literals[Encoding] | Output<Encoding>>] extends [never] ? Output<Combined<EncodingOf<Given>>> : Entry<Combined<EncodingOf<Given>>>;

/** What a builder returned. */
interface Declared<Builder extends string, Named = unknown> {
    readonly [declaration]: readonly [Builder, Named];
}

interface Carrying<Fields> {
    readonly [phantom]: Fields;
}

type RowsOf<Given, Field extends string> = Given extends Carrying<infer Fields> ? Field extends keyof Fields ? Fields[Field] : never : Rows<Literals[Encoding] | Entry<Encoding>>;

/** What can stand in for a request, or for any request where the type does not say which one it is. */
type Substitute<Kinds, Request> = Request extends Declared<infer Builder extends string> ? Kinds[Builder & keyof Kinds] : Kinds[keyof Kinds];

type Undeclared = { readonly [declaration]?: never };

type Rows<Row> = Readonly<Record<string, Row>>;

interface Outputs {
    readonly segment: string;
    readonly fields: Rows<Encoding>;
}

type Child = Readonly<Record<'kind' | 'implied' | 'field' | 'row' | 'builder', string>>;

interface Declaration {
    readonly kind: string;
    readonly name: string;
    readonly record?: unknown;
    readonly reference?: string | undefined;
    readonly address?: string | undefined;
    readonly isRecorded?: boolean | undefined;
    readonly rows?: ReadonlyMap<string | undefined, unknown>;
    readonly outputs?: Outputs | undefined;
    readonly output?: { readonly field: string; readonly producer?: unknown };
    readonly isValue?: boolean | undefined;
    readonly data?: { readonly content: unknown };
    readonly call?: Error;
}

interface Conversion {
    readonly children: Child & { readonly outputs?: Outputs };
    readonly linked: { readonly tag: string; readonly shape: string; readonly child: Child };
    readonly recorded: { readonly tag: string; readonly kind: string };
    readonly sole: Child;
    readonly copied: { readonly tag: string; readonly dropped: ReadonlyArray<string> };
    readonly tree: string;
}

interface Call {
    readonly builder: string;
    readonly kind: string;
    readonly tag?: string;
    readonly arguments?: ReadonlyArray<string>;
    readonly leading?: string;
    readonly identity?: readonly [field: string, kind: string | null];
    readonly shared?: readonly [field: string, kind: string];
    readonly isValue?: boolean;
    readonly constants?: Rows<string>;
    readonly declarations?: Rows<string | readonly [string]>;
    readonly converted?: Rows<Partial<Conversion>>;
    readonly outputs?: Outputs;
    readonly rows?: Rows<{ readonly field: string; readonly kind: string }>;
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [READING]

const isRecord = (value: unknown): value is Rows<unknown> => ['[object Object]', '[object Module]'].includes(Object.prototype.toString.call(value));

const mapped = (rows: unknown, change: (row: unknown, key: string | number) => unknown): unknown =>
    Array.isArray(rows) ? Array.from(rows, change)
    : isRecord(rows) ? Object.fromEntries(Object.entries(rows).map(([key, row]) => [key, change(row, key)] as const))
    : rows;

const declared = (value: unknown): Declaration | undefined => (value as { readonly [declaration]?: Declaration } | null | undefined)?.[declaration];

const shown = (value: unknown): string => declared(value)?.name ?? (typeof value === 'function' ? `the uncalled \`${value.name}\`` : inspect(value, { depth: -1 }));

const choice = (words: Iterable<string>): string => new Intl.ListFormat('en', { type: 'disjunction' }).format(words);

const keysOf = (holder: unknown, value: unknown): ReadonlyArray<string> =>
    Object.entries(declared(holder)?.rows?.get(declared(value)?.kind) ?? {}).flatMap(([key, row]) => (row === value ? [key] : []));

const underKeys = (keys: ReadonlyArray<string>, advice: string): string => (keys.length === 0 ? 'under no key' : `as ${keys.join(' and ')}. ${advice}`);

const addressesOf = (producer: unknown, holders: ReadonlyArray<unknown>): ReadonlyArray<string> => {
    const { address, outputs } = declared(producer) ?? {};
    return address === undefined ? holders.flatMap((holder) => keysOf(holder, producer).map((key) => `${declared(holder)?.reference}/${outputs?.segment}:${key}`)) : [address];
};

// --- [BUILDING]

const recordOf = (value: unknown): unknown => {
    const record = declared(value)?.record;
    return record === undefined ? value : recordOf(record);
};

const createHandle = (mark: Declaration, members: Rows<unknown> = {}): object => {
    const refuseText = (): never => { throw new TypeError(`${mark.name} has no text yet. Write join\`\` before the text that holds it`); };
    const handle = Object.defineProperties({ ...members }, {
        [declaration]: { value: mark },
        ...mark.output && { [Symbol.toPrimitive]: { value: refuseText } },
        ...mark.record !== undefined && { toJSON: { value: () => recordOf(mark.record) } },
    });
    const outputs = Object.keys(mark.outputs?.fields ?? {}).map((field) => [field, createHandle({ kind: 'output', name: `${mark.name}.${field}`, output: { field, producer: handle }, isValue: true })] as const);
    return Object.assign(handle, Object.fromEntries(outputs));
};

const createChild = (record: unknown, key: string | number, { kind, row, outputs }: Conversion['children'], parent: string | undefined): object => {
    const address = `${parent}/${kind}:${key}`;
    return createHandle({ kind: row, name: address, record, reference: address, address, outputs });
};

const selectChild = (value: unknown, { builder, field }: Child): unknown => {
    const parent = declared(value);
    if (parent?.kind !== builder) return value;
    const [only, ...others] = Object.entries((value as Rows<object>)[field] ?? {});
    if (others.length > 0) throw new TypeError(`${parent.name} has several ${field}. Choose ${choice(Object.keys((value as Rows<object>)[field] ?? {}))}`);
    return only?.[1];
};

const selectRow = (holder: object, value: unknown): object => {
    const mark = declared(value);
    const keys = keysOf(holder, value);
    if (mark === undefined || keys.length !== 1) throw new TypeError(`${shown(holder)} declares ${shown(value)} ${underKeys(keys, 'Declare one for each key')}`);
    const [address] = addressesOf(value, [holder]);
    return createHandle({ ...mark, reference: mark.reference ?? address, address });
};

const convertField = (value: unknown, { children, linked, recorded, sole, copied, tree }: Partial<Conversion>, parent: string | undefined): unknown => {
    const content = recordOf(value);
    const source = copied && isRecord(content) ? content[copied.tag] : undefined;
    return sole ? selectChild(value, sole)
    : children ? mapped(value, (options, key) => (isRecord(options) ? createChild(options, key, children, parent) : options))
    : linked ? mapped(value, (row) => {
        const target = selectChild(row, linked.child);
        return declared(target)?.kind === linked.child.row ? { [linked.tag]: target } : target;
    })
    : recorded ? mapped(value, (row) => (declared(row)?.kind === recorded.kind ? { [recorded.tag]: row } : row))
    : copied && isRecord(source) ? Object.fromEntries(Object.entries(source).filter(([key]) => !copied.dropped.includes(key)))
    : tree === undefined ? value
    : createHandle({ kind: 'data', name: 'data', data: { content: value } });
};

const collectDeclarations = (builder: string, declarations: Rows<string | readonly [string]>, given: ReadonlyArray<unknown>) => {
    const rows = Map.groupBy(given, (item) => {
        const kind = declared(item)?.kind;
        if (kind === undefined ? isRecord(item) : kind in declarations) return kind;
        throw new TypeError(`${builder}() takes ${choice(Object.keys(declarations))} as its builder returns it, and was given ${shown(item)}`);
    });
    const fields = rows.entries().flatMap(([kind, items]): ReadonlyArray<readonly [string, unknown]> => {
        const field = kind === undefined ? undefined : declarations[kind];
        if (kind === undefined && items.length > 1) throw new TypeError(`${builder}() takes one object with options`);
        if (typeof field === 'string' && items.length > 1) throw new TypeError(`${builder}() takes one ${kind}`);
        return field === undefined ? items.flatMap((options) => Object.entries(options as object)) : [typeof field === 'string' ? [field, items[0]] : [field[0], items]];
    });
    return { rows, fields };
};

const build = (call: Call, stated: ReadonlyArray<unknown>): unknown => {
    const { builder, kind, tag, leading, identity, shared, isValue, constants, declarations, outputs, rows: held = {}, converted: changes = {}, arguments: positional = [] } = call;
    const names = leading === undefined || isRecord(stated[0]) ? positional : [leading];
    const options = stated.slice(names.length);
    const { rows, fields } = declarations === undefined ? { rows: [], fields: Object.entries(options[0] ?? {}) } : collectDeclarations(builder, declarations, options);
    const argumentsByName = names.slice(0, stated.length).map((name, index) => [name, stated[index]] as const);
    const given: Rows<unknown> = { ...Object.fromEntries([...fields, ...argumentsByName]), ...constants };
    const address = ([field, prefix]: readonly [string, string | null]): string | undefined => (typeof given[field] === 'string' ? [prefix ?? [], given[field]].flat().join(':') : undefined);
    const id = identity && address(identity);
    if (identity && id === undefined) throw new TypeError(`${builder}() takes its ${identity[1] === null ? 'address' : 'name'} as text, and was given ${shown(given[identity[0]])}`);
    const record = mapped({ ...given, ...identity && { [identity[0]]: id } }, (value, field) => convertField(value, changes[field] ?? {}, id)) as Rows<unknown>;
    const parts = Object.entries(changes).map(([field, { children, linked }]) => [children?.row ?? linked?.shape, record[field] ?? {}] as const);
    const entries = Object.values(held).map(({ field, kind: row }) => [row, record[field] ?? {}] as const);
    const children = Object.entries(changes).flatMap(([field, { children: child }]) => {
        const handles = record[field];
        return child ? [[field, isRecord(handles) && Object.keys(handles).length > 0 ? handles : { [child.implied]: createChild(undefined, child.implied, child, id) }] as const] : [];
    });
    const reference = tag === undefined ? id : shared && address(shared);
    const handle = createHandle({
        kind,
        name: reference ?? `${builder}(...)`,
        record: tag === undefined ? record : { [tag]: record },
        reference,
        address: tag === undefined ? id : undefined,
        isRecorded: identity?.[1] === null,
        rows: new Map<string | undefined, unknown>([...rows, ...parts, ...entries]),
        outputs,
        isValue,
        call: new Error(builder),
    }, Object.fromEntries(children));
    return Object.assign(handle, Object.fromEntries(Object.keys(held).map((word) => [word, (value: unknown) => selectRow(handle, value)])));
};

const declareSetting = (value: unknown): unknown =>
    createHandle({ kind: 'setting', name: 'setting(...)', record: value, outputs: { segment: 'setting', fields: {} }, output: { field: 'value' }, isValue: true, call: new Error('setting') });

/** Value of an app that other values can use. State it under a key in the settings of the app. */
const setting = <const Value extends Literals[Encoding] | Entry<Encoding>>(value: Value): Setting<EncodingOf<Value>> => declareSetting(value) as Setting<EncodingOf<Value>>;

/** Text with values in it, as in join`postgres://${db.host}:${db.port}`. It is secret once one of them is. */
const join = <const Parts extends ReadonlyArray<Literals[Encoding] | Output<Encoding>>>(text: TemplateStringsArray, ...values: Parts): Output<'secret' extends EncodingOf<Parts[number]> ? 'secret' : 'text'> => {
    const parts = text.flatMap((part, index) => [...part === '' ? [] : [part], ...values.slice(index, index + 1)]);
    return build({ arguments: ['parts'], builder: 'join', kind: 'join', tag: 'join', isValue: true }, [parts]) as Output<'secret' extends EncodingOf<Parts[number]> ? 'secret' : 'text'>;
};

// --- [EXPORTS] -------------------------------------------------------------------------

export {
    addressesOf, build, type Carrying, type Compatible, type Declaration, type Declared, declared, type Derived, type Encoding, type EncodingOf, type EncodingsAt, type Entry, isRecord, join, keysOf, type Literals, mapped, type Output,
    type Public, type RowsOf, type Setting, setting, shown, type Substitute, type Undeclared, underKeys,
};
