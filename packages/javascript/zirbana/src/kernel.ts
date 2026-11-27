import { inspect } from 'node:util';
import manifest from '../package.json' with { type: 'json' };

// --- [TYPES] ---------------------------------------------------------------------------

type Kind = readonly [word: string, field: string, tags: ReadonlyArray<string>];

type Accepted = {
    readonly kinds?: ReadonlyArray<Kind>;
    readonly rows?: boolean;
    readonly builders?: ReadonlyArray<readonly [builder: (...taken: never) => unknown, word: string]>;
    readonly words?: ReadonlyArray<string>;
    readonly tags?: ReadonlyArray<string>;
    readonly each?: Accepted;
};

// --- [CONSTANTS] -----------------------------------------------------------------------

export const version: string = manifest.version;

export const reference: unique symbol = Symbol('reference');

export const called: unique symbol = Symbol.for('zirbana.called');

const alternatives = new Intl.ListFormat('en', { type: 'disjunction' });

// --- [OPERATIONS] ----------------------------------------------------------------------

const held = (value: unknown): value is object => typeof value === 'object' && value !== null;

const refused = (builder: string, field: string, wanted: string, value: unknown): TypeError => new TypeError(`${builder}(): \`${field}\` takes ${wanted}, and was given ${inspect(value)}`);

const wanted = ({ kinds = [], rows = false, builders = [], words = [], tags = [], each }: Accepted): string => {
    const grouped = (listed: ReadonlyArray<string>, how: string): ReadonlyArray<string> => (listed.length === 0 ? [] : [`${alternatives.format(listed)} ${how}`]);
    return alternatives.format([
        ...grouped(kinds.map(([word]) => word), 'as a builder returned it'),
        ...(rows ? ['a row as a builder returned it'] : []),
        ...grouped(builders.map(([taken]) => taken.name), 'uncalled'),
        ...words.map((word) => `\`${word}\``),
        ...tags.map((tag) => `a record under \`${tag}\` as a builder returned it`),
        ...(each === undefined ? [] : [`a list, each ${wanted(each)}`]),
    ]);
};

const identity = (value: unknown, [word, field, tags]: Kind): string | undefined => {
    if (!held(value) || !(called in value)) return undefined;
    const tagged: unknown = tags.length === 0 ? value : tags.values().filter((tag) => tag in value).map((tag) => Reflect.get(value, tag)).next().value;
    const id: unknown = held(tagged) ? Reflect.get(tagged, field) : undefined;
    return typeof id === 'string' && id.startsWith(`${word}:`) ? id : undefined;
};

export function written<Value>(value: Value): Value {
    if (!held(value)) return value;
    const stack = new Error();
    return Object.defineProperty(value, called, { value: () => stack });
}

export function distinct<Word extends string>(word: Word): Word {
    return Object(word);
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
): { readonly [Key in keyof Rows]: Rows[Key] & { readonly [reference]: Reference } } {
    if (!held(rows) || Array.isArray(rows)) throw refused(builder, field, 'a map of rows', rows);
    const attached = Object.entries(rows).map(([key, row]: readonly [string, unknown]) => {
        if (!held(row) || Array.isArray(row)) throw refused(builder, `${field}.${key}`, 'a row', row);
        return [key, Object.defineProperty({ ...row }, reference, { value: of(key) })] as const;
    });
    return Object.fromEntries(attached) as { readonly [Key in keyof Rows]: Rows[Key] & { readonly [reference]: Reference } };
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
    return paths.reduce<unknown>(at, value) as Value;
}

export function refer<Printed>(value: unknown, accepted: Accepted, builder: string, field: string): Printed {
    const { kinds = [], rows = false, builders = [], words = [], tags = [], each } = accepted;
    if (Array.isArray(value) && each !== undefined) return value.map((item: unknown) => refer<unknown>(item, each, builder, field)) as Printed;
    const attached: unknown = rows && held(value) && reference in value ? Reflect.get(value, reference) : undefined;
    const identified = kinds.values().map((kind) => identity(value, kind)).find((id) => id !== undefined);
    const uncalled = builders.find(([taken]) => taken === value)?.[1];
    const worded = typeof value === 'string' && words.includes(value) ? value : undefined;
    const tagged = held(value) && called in value && tags.some((tag) => tag in value) ? value : undefined;
    const found = attached ?? identified ?? uncalled ?? worded ?? tagged;
    if (found === undefined) throw refused(builder, field, wanted(accepted), value);
    return found as Printed;
}
