// --- [TYPES] ---------------------------------------------------------------------------

interface Defaults {
    readonly parsers: Readonly<Record<number, ((text: unknown) => unknown) | undefined>>;
    readonly serializers: Readonly<Record<number, ((value: unknown) => unknown) | undefined>>;
}

type Typed = readonly [type: number, value: unknown];

type Moment = (type: number) => readonly [type: number, read: (text: string) => unknown];

type Moments = ReadonlyMap<number, (text: string) => unknown>;

type Write = (parameter: Typed) => unknown;

type Run = (sql: postgres.ISql<{}>, text: string, parameters: readonly Typed[], columns: readonly number[]) => postgres.PendingQuery<any>;

// --- [OPERATIONS] ----------------------------------------------------------------------

const defaults: Defaults = postgres({ infer: false }).options;

const moment: Moment = (type) => [type, (text) => {
    if (text.includes("infinity")) throw new RangeError(`A Date cannot hold ${text}`);
    return defaults.parsers[type]?.(text);
}];

const moments: Moments = new Map([1_082, 1_114, 1_115, 1_182, 1_184, 1_185].map(moment));

const write: Write = ([type, value]) => {
    if (value === null || value === undefined) return value;
    if (type !== 199 || !Array.isArray(value)) return defaults.serializers[type]?.(value);
    return defaults.serializers[1_009]?.(value.map((document) => document === null ? null : JSON.stringify(document)));
};

const run: Run = (sql, text, parameters, columns) => {
    const values = parameters.map((parameter) => sql.typed(write(parameter), 705));
    const readers = columns.map((type) => moments.get(type) ?? defaults.parsers[type]);
    return sql.unsafe(text, values, { prepare: true, simple: false }).parsers((_, index) => readers[index]).transform(false);
};
