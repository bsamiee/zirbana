// --- [TYPES] ---------------------------------------------------------------------------

/** Array of any number of dimensions. */
export type List<Item> = readonly (Item | List<Item>)[];

type Codecs = Readonly<Record<number, ((value: unknown) => unknown) | undefined>>;

// --- [OPERATIONS] ----------------------------------------------------------------------

const driver = {
    defaults: postgres({ infer: false }).options as unknown as { readonly parsers: Codecs; readonly serializers: Codecs },
    moments: new Set([1_082, 1_114, 1_115, 1_182, 1_184, 1_185]),
    reader: (type: number): ((text: string) => unknown) | undefined => {
        const parse = driver.defaults.parsers[type];
        return driver.moments.has(type)
            ? (text) => {
                if (text.includes("infinity")) throw new RangeError(`A Date cannot hold ${text}`);
                return parse?.(text);
            }
            : parse;
    },
    write: (type: number, value: unknown): unknown => {
        if (value === null || value === undefined) return value;
        if (type !== 199 || !Array.isArray(value)) return driver.defaults.serializers[type]?.(value);
        return driver.defaults.serializers[1_009]?.(value.map((document) => document === null ? null : JSON.stringify(document)));
    },
    run: (sql: postgres.ISql<{}>, text: string, parameters: readonly (readonly [type: number, value: unknown])[], columns: readonly number[]): postgres.PendingQuery<any> => {
        const values = parameters.map(([type, value]) => sql.typed(driver.write(type, value) as never, 705));
        const readers = columns.map((type) => driver.reader(type));
        return sql.unsafe(text, values, { prepare: true, simple: false }).parsers((_, index) => readers[index]).transform(false);
    },
};
