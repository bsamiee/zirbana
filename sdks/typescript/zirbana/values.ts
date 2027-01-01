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

/** Object at an address, or every object where the type does not say which one it is. */
type ProducerAt<Producers, Address extends string> = Producers[[KindOf<Address> & keyof Producers] extends [never] ? keyof Producers : KindOf<Address> & keyof Producers];

/** Names of the values an object supplies. */
type FieldOf<Producer> = Producer extends unknown ? { [Key in keyof Producer]: Producer[Key] extends Output<Encoding> ? Key : never }[keyof Producer] : never;

type Supplied<Producer, Field> = Output<Producer extends { readonly [Key in Field & string]: Output<infer Type> } ? Type : never>;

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

interface Children {
    readonly field: string;
    readonly kind: string;
    readonly implied: string;
    readonly row: string;
    readonly outputs?: Outputs;
}

interface Declaration {
    readonly kind: string;
    readonly name: string;
    readonly record?: unknown;
    readonly reference?: string | undefined;
    readonly address?: string | undefined;
    readonly children?: string | undefined;
    readonly rows?: ReadonlyMap<string | undefined, unknown>;
    readonly outputs?: Outputs | undefined;
    readonly output?: { readonly field: string; readonly producer?: unknown };
    readonly isValue?: boolean | undefined;
    readonly data?: { readonly content: unknown };
    readonly call?: Error;
}

type Conversion = 'sole' | 'tree' | { readonly address: string } | { readonly linked: string } | { readonly copied: { readonly tag: string; readonly dropped: ReadonlyArray<string> } };

interface Call {
    readonly builder: string;
    readonly kind: string;
    readonly tag?: string;
    readonly arguments?: ReadonlyArray<string>;
    readonly leading?: string;
    readonly isValue?: boolean;
    readonly constants?: Rows<string>;
    readonly declarations?: Rows<string | readonly [string]>;
    readonly converted?: Rows<Conversion>;
    readonly children?: Children;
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

const createChild = (record: unknown, key: string | number, { kind, row, outputs }: Children, parent: string | undefined): object => {
    const address = `${parent}/${kind}:${key}`;
    return createHandle({ kind: row, name: address, record, reference: address, address, outputs });
};

const selectSole = (value: unknown): unknown => {
    const { name, children } = declared(value) ?? {};
    if (children === undefined) return value;
    const [only, ...others] = Object.entries((value as Rows<Rows<object>>)[children] ?? {});
    if (others.length > 0) throw new TypeError(`${name} has several ${children}. Choose ${choice(Object.keys((value as Rows<Rows<object>>)[children] ?? {}))}`);
    return only?.[1];
};

const selectRow = (holder: object, value: unknown): object => {
    const mark = declared(value);
    const keys = keysOf(holder, value);
    if (mark === undefined || keys.length !== 1) throw new TypeError(`${shown(holder)} declares ${shown(value)} ${underKeys(keys, 'Declare one for each key')}`);
    const [address] = addressesOf(value, [holder]);
    return createHandle({ ...mark, reference: mark.reference ?? address, address });
};

const linkRow = (row: unknown, tag: string): unknown => {
    const target = selectSole(row);
    const mark = declared(target);
    return mark?.address !== undefined && (mark.record === mark.address || mark.call === undefined) ? { [tag]: target } : target;
};

const convertField = (value: unknown, conversion: Conversion | undefined): unknown => {
    if (conversion === undefined) return value;
    if (conversion === 'sole') return selectSole(value);
    if (conversion === 'tree') return createHandle({ kind: 'data', name: 'data', data: { content: value } });
    if ('address' in conversion) return `${conversion.address}:${value as string}`;
    if ('linked' in conversion) return mapped(value, (row) => linkRow(row, conversion.linked));
    const { tag, dropped } = conversion.copied;
    const content = recordOf(value);
    const source = isRecord(content) ? content[tag] : undefined;
    return isRecord(source) ? Object.fromEntries(Object.entries(source).filter(([key]) => !dropped.includes(key))) : value;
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
    const { builder, kind, tag, leading, isValue, constants, declarations, outputs, children, rows: held = {}, converted = {}, arguments: positional = [] } = call;
    const names = leading === undefined || isRecord(stated[0]) ? positional : [leading];
    const options = stated.slice(names.length);
    const { rows, fields } = declarations === undefined ? { rows: [], fields: Object.entries(options[0] ?? {}) } : collectDeclarations(builder, declarations, options);
    const argumentsByName = names.slice(0, stated.length).map((name, index) => [name, stated[index]] as const);
    const given: Rows<unknown> = { ...Object.fromEntries([...fields, ...argumentsByName]), ...constants };
    const { id: identity, name } = given;
    const isIdentified = names.includes('id');
    const isRecorded = isIdentified && converted['id'] === undefined;
    if (isIdentified && typeof identity !== 'string') throw new TypeError(`${builder}() takes its ${isRecorded ? 'address' : 'name'} as text, and was given ${shown(identity)}`);
    const id = isIdentified ? convertField(identity, converted['id']) as string : undefined;
    const childrenOf = (nested: unknown, child: Children): unknown => mapped(nested, (row, key) => (isRecord(row) ? createChild(row, key, child, id) : row));
    const record = mapped(given, (value, field) => (field === children?.field ? childrenOf(value, children) : convertField(value, converted[field]))) as Rows<unknown>;
    const entries = [...children ? [{ field: children.field, kind: children.row }] : [], ...Object.values(held)].map(({ field, kind: row }) => [row, record[field] ?? {}] as const);
    const handles = children && record[children.field];
    const addressable = children && { [children.field]: isRecord(handles) && Object.keys(handles).length > 0 ? handles : { [children.implied]: createChild(undefined, children.implied, children, id) } };
    const reference = tag === undefined ? id : outputs && typeof name === 'string' ? `${outputs.segment}:${name}` : undefined;
    const handle = createHandle({
        kind,
        name: reference ?? `${builder}(...)`,
        record: isRecorded ? id : tag === undefined ? record : { [tag]: record },
        reference,
        address: tag === undefined ? id : undefined,
        children: children?.field,
        rows: new Map<string | undefined, unknown>([...rows, ...entries]),
        outputs,
        isValue,
        call: new Error(builder),
    }, addressable);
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
    addressesOf, build, type Carrying, type Compatible, type Declaration, type Declared, declared, type Derived, type Encoding, type EncodingOf, type Entry, type FieldOf, isRecord, join, keysOf, type Literals, mapped, type Output,
    type ProducerAt, type Public, type RowsOf, type Setting, setting, shown, type Substitute, type Supplied, type Undeclared, underKeys,
};
