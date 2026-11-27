import manifest from '../package.json' with { type: 'json' };

export const { version } = manifest;

export const reference: unique symbol = Symbol('reference');

export const called: unique symbol = Symbol('called');

export function written<Value>(value: Value): Value {
    if (typeof value !== 'object' || value === null) return value;
    const stack = new Error();
    return Object.assign(value, { [called]: () => stack });
}

export function attach<Rows extends { readonly [key: string]: object }, Reference>(
    rows: Rows,
    of: (key: string) => Reference,
): { readonly [Key in keyof Rows]: Rows[Key] & { readonly [reference]: Reference } } {
    return Object.fromEntries(Object.entries(rows).map(([key, row]) => [key, { ...row, [reference]: of(key) }])) as { readonly [Key in keyof Rows]: Rows[Key] & { readonly [reference]: Reference } };
}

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

type Kind = readonly [word: string, field: string, tags: ReadonlyArray<string>];

const refused = (builder: string, field: string, wanted: string, value: unknown): TypeError =>
    new TypeError(`${builder}(): \`${field}\` takes ${wanted}, and was given ${typeof value === 'function' ? value.name : String(JSON.stringify(value) ?? value)}`);

const identity = (value: unknown, [word, field, tags]: Kind): string | undefined => {
    if (typeof value !== 'object' || value === null || !(called in value)) return undefined;
    const held: unknown = tags.length === 0 ? value : tags.filter((tag) => tag in value).map((tag) => Reflect.get(value, tag))[0];
    const id: unknown = typeof held === 'object' && held !== null ? Reflect.get(held, field) : undefined;
    return typeof id === 'string' && id.startsWith(`${word}:`) ? id : undefined;
};

export function named<Word extends string>(word: Word, name: string, builder: string): `${Word}:${string}` {
    if (typeof name !== 'string') throw refused(builder, 'name', 'text', name);
    return `${word}:${name}`;
}

export function thing<Word extends string>(value: object, kind: readonly [word: Word, field: string, tags: ReadonlyArray<string>], builder: string, field: string): `${Word}:${string}` {
    const id = identity(value, kind);
    if (id === undefined) throw refused(builder, field, `a ${kind[0]} a builder returned`, value);
    return id as `${Word}:${string}`;
}

export function row<Reference>(value: { readonly [reference]: Reference }, builder: string, field: string): Reference {
    if (typeof value !== 'object' || value === null || !(reference in value)) throw refused(builder, field, 'a row a builder returned', value);
    return value[reference];
}

export function among<Printed>(value: unknown, kinds: ReadonlyArray<Kind>, rows: boolean, words: ReadonlyArray<readonly [builder: unknown, word: string]> = []): Printed {
    if (Array.isArray(value)) return value.map((item: unknown) => among<unknown>(item, kinds, rows, words)) as Printed;
    const attached = rows && typeof value === 'object' && value !== null && reference in value ? Reflect.get(value, reference) : undefined;
    const said = words.find(([taken]) => taken === value)?.[1];
    return (attached ?? kinds.map((kind) => identity(value, kind)).find((id) => id !== undefined) ?? said ?? value) as Printed;
}

export function word<Word extends string>(value: unknown, words: ReadonlyArray<readonly [builder: unknown, word: Word]>, builder: string, field: string): Word {
    const found = words.find(([taken]) => taken === value);
    if (found === undefined) throw refused(builder, field, `one of the builders ${words.map(([taken]) => String(Reflect.get(Object(taken), 'name'))).join(', ')}, uncalled`, value);
    return found[1];
}

export function some<Item, Printed>(items: readonly [Item, ...ReadonlyArray<Item>], each: (item: Item) => Printed): readonly [Printed, ...ReadonlyArray<Printed>] {
    const [first, ...rest] = items;
    return [each(first), ...rest.map(each)];
}
