// The kernel of the declaring package, written by hand: what every generated builder reads.

import manifest from '../package.json' with { type: 'json' };

/** Release of this package, which every document it prints states as its schema. */
export const { version } = manifest;

/** Key a builder attaches a reference to each row it returns under, which `JSON.stringify` leaves out of the printed document. */
export const reference: unique symbol = Symbol('reference');

/**
 * Key the stack a builder was called from sits under on each record it returns, behind a function, which `JSON.stringify` leaves out and a copy by
 * spread keeps.
 */
export const called: unique symbol = Symbol('called');

/**
 * `value`, holding the stack of the call to the builder that returns it, which the runner reads the writer's frame off. A writer's log of the record
 * shows the function it sits behind, where a stack held bare would print whole and stay formatted as text, leaving the runner no frame to read.
 */
export function written<Value>(value: Value): Value {
    if (typeof value !== 'object' || value === null) return value;
    const stack = new Error();
    return Object.assign(value, { [called]: () => stack });
}

/**
 * Each row of `rows` copied with the reference `of` makes of its key attached under `reference`, so one row passed to two builders carries each one's,
 * under the keys `rows` holds.
 */
export function attach<Rows extends { readonly [key: string]: object }, Reference>(
    rows: Rows,
    of: (key: string) => Reference,
): { readonly [Key in keyof Rows]: Rows[Key] & { readonly [reference]: Reference } } {
    return Object.fromEntries(Object.entries(rows).map(([key, row]) => [key, { ...row, [reference]: of(key) }])) as { readonly [Key in keyof Rows]: Rows[Key] & { readonly [reference]: Reference } };
}

/**
 * A copy of `value` in which the value at the end of each path of steps, a key of a record or `null` for each value of a map, is the key of `keys` whose
 * value is that same object, where one key alone holds it, and the value as passed otherwise, which the document refuses at its path.
 */
export function keyed<Value>(value: Value, keys: { readonly [key: string]: unknown } | undefined, paths: ReadonlyArray<ReadonlyArray<string | null>>): Value {
    const named = (held: unknown): unknown => {
        const [only, ...more] = Object.entries(keys ?? {}).filter(([, kept]) => kept === held);
        return only !== undefined && more.length === 0 ? only[0] : held;
    };
    const at = (held: unknown, [step, ...rest]: ReadonlyArray<string | null>): unknown => {
        if (step === undefined) return named(held);
        if (typeof held !== 'object' || held === null) return held;
        if (step === null) return Object.fromEntries(Object.entries(held).map(([key, item]) => [key, at(item, rest)]));
        return step in held ? { ...held, [step]: at(Reflect.get(held, step), rest) } : held;
    };
    return paths.reduce<unknown>(at, value) as Value;
}

/** A kind of thing a field refers to: the word that opens its identity, the field that holds it, and the tags a vendor's builder holds that field under. */
type Kind = readonly [word: string, field: string, tags: ReadonlyArray<string>];

/** A refusal of the value `field` of `builder` was given, which takes what `wanted` names. */
const refused = (builder: string, field: string, wanted: string, value: unknown): TypeError =>
    new TypeError(`${builder}(): \`${field}\` takes ${wanted}, and was given ${typeof value === 'function' ? value.name : String(JSON.stringify(value) ?? value)}`);

/** The identity of a thing of kind `kind` that a builder returned, which `value` holds under one of `tags`, or in place where `tags` holds none. */
const identity = (value: unknown, [word, field, tags]: Kind): string | undefined => {
    if (typeof value !== 'object' || value === null || !(called in value)) return undefined;
    const held: unknown = tags.length === 0 ? value : tags.filter((tag) => tag in value).map((tag) => Reflect.get(value, tag))[0];
    const id: unknown = typeof held === 'object' && held !== null ? Reflect.get(held, field) : undefined;
    return typeof id === 'string' && id.startsWith(`${word}:`) ? id : undefined;
};

/** The identity `<word>:<name>` of the thing `builder` makes of the name it was given: refused where that name is no text. */
export function named<Word extends string>(word: Word, name: string, builder: string): `${Word}:${string}` {
    if (typeof name !== 'string') throw refused(builder, 'name', 'text', name);
    return `${word}:${name}`;
}

/** The identity of the thing of `kind` that `value`, the value `field` of `builder` was given, is: refused where no builder of that kind returned it. */
export function thing<Word extends string>(value: object, kind: readonly [word: Word, field: string, tags: ReadonlyArray<string>], builder: string, field: string): `${Word}:${string}` {
    const id = identity(value, kind);
    if (id === undefined) throw refused(builder, field, `a ${kind[0]} a builder returned`, value);
    return id as `${Word}:${string}`;
}

/** The reference a builder attached to `value`, the row `field` of `builder` was given: refused where no builder attached one. */
export function row<Reference>(value: { readonly [reference]: Reference }, builder: string, field: string): Reference {
    if (typeof value !== 'object' || value === null || !(reference in value)) throw refused(builder, field, 'a row a builder returned', value);
    return value[reference];
}

/**
 * `value` as its document prints it, of the type `Printed`, the field holding it states: the reference attached to it where `rows` and it is a row, the
 * identity of the thing it is where it is one of `kinds`, the word of the builder it is where it is one of `words`, passed uncalled, each item alike
 * where it is a list, and itself otherwise, a value of the union printed whole.
 */
export function among<Printed>(value: unknown, kinds: ReadonlyArray<Kind>, rows: boolean, words: ReadonlyArray<readonly [builder: unknown, word: string]> = []): Printed {
    if (Array.isArray(value)) return value.map((item: unknown) => among<unknown>(item, kinds, rows, words)) as Printed;
    const attached = rows && typeof value === 'object' && value !== null && reference in value ? Reflect.get(value, reference) : undefined;
    const said = words.find(([taken]) => taken === value)?.[1];
    return (attached ?? kinds.map((kind) => identity(value, kind)).find((id) => id !== undefined) ?? said ?? value) as Printed;
}

/** The word of the builder `value` is among `words`, the builders `field` of `builder` takes uncalled: refused where it is none of them. */
export function word<Word extends string>(value: unknown, words: ReadonlyArray<readonly [builder: unknown, word: Word]>, builder: string, field: string): Word {
    const found = words.find(([taken]) => taken === value);
    if (found === undefined) throw refused(builder, field, `one of the builders ${words.map(([taken]) => String(Reflect.get(Object(taken), 'name'))).join(', ')}, uncalled`, value);
    return found[1];
}

/** Each item of `items`, a list of at least one, as `each` prints it, a list of at least one too. */
export function some<Item, Printed>(items: readonly [Item, ...ReadonlyArray<Item>], each: (item: Item) => Printed): readonly [Printed, ...ReadonlyArray<Printed>] {
    const [first, ...rest] = items;
    return [each(first), ...rest.map(each)];
}
