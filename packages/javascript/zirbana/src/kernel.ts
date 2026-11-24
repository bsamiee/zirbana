// The kernel of the declaring package, written by hand: what every generated builder reads.

import manifest from '../package.json' with { type: 'json' };

/** Release of this package, which every document it prints states as its schema. */
export const { version } = manifest;

/** Key a builder attaches a reference to each row it returns under, which `JSON.stringify` leaves out of the printed document. */
export const reference: unique symbol = Symbol('reference');

/**
 * `value`, holding where the builder that returns it was called under a symbol each runtime names alike, which `JSON.stringify` leaves out and a copy by
 * spread keeps. The engine's loader reads the frame that called the builder off it, to name the line of the writer's source a refused value was written on.
 */
export function written<Value>(value: Value): Value {
    return typeof value === 'object' && value !== null ? Object.assign(value, { [Symbol.for('zirbana.written')]: new Error() }) : value;
}

/**
 * Each row of `rows` copied with the reference `of` makes of its key attached under `reference`, so one row passed to two builders carries each one's,
 * under the keys `rows` holds. It is absent where `rows` is, as the document leaves it out, so a row read off a builder given none fails where it is read.
 */
export function attach<Rows extends { readonly [key: string]: object }, Reference>(
    rows: Rows | undefined,
    of: (key: string) => Reference,
): { readonly [Key in keyof Rows]: Rows[Key] & { readonly [reference]: Reference } } {
    return (rows && Object.fromEntries(Object.entries(rows).map(([key, row]) => [key, { ...row, [reference]: of(key) }]))) as { readonly [Key in keyof Rows]: Rows[Key] & { readonly [reference]: Reference } };
}

/**
 * A copy of `value` in which each value of the map at the end of each path of keys is the key of `keys` whose value is that same object, where one key
 * alone holds it, and the value as passed otherwise, which the document refuses at its path.
 */
export function keyed<Value>(value: Value, keys: { readonly [key: string]: unknown } | undefined, paths: ReadonlyArray<ReadonlyArray<string>>): Value {
    const named = (held: unknown): unknown => {
        const [only, ...more] = Object.entries(keys ?? {}).filter(([, kept]) => kept === held);
        return only !== undefined && more.length === 0 ? only[0] : held;
    };
    const at = (held: unknown, [step, ...rest]: ReadonlyArray<string>): unknown => {
        if (typeof held !== 'object' || held === null) return held;
        const entries: { readonly [key: string]: unknown } = { ...held };
        if (step === undefined) return Object.fromEntries(Object.entries(entries).map(([key, item]) => [key, named(item)]));
        return step in entries ? { ...entries, [step]: at(entries[step], rest) } : held;
    };
    return paths.reduce<unknown>(at, value) as Value;
}
