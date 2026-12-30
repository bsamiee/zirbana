// --- [OPERATIONS] ----------------------------------------------------------------------

const driver = {
    defaults: postgres({ infer: false }).options,
    moments: new Set([1_082, 1_114, 1_115, 1_182, 1_184, 1_185]),
    reader: (type) => {
        const parse = driver.defaults.parsers[type];
        return driver.moments.has(type)
            ? (text) => {
                if (text.includes("infinity")) throw new RangeError(`A Date cannot hold ${text}`);
                return parse?.(text);
            }
            : parse;
    },
    write: ([type, value]) => {
        if (value === null || value === undefined) return value;
        if (type !== 199 || !Array.isArray(value)) return driver.defaults.serializers[type]?.(value);
        return driver.defaults.serializers[1_009]?.(value.map((document) => document === null ? null : JSON.stringify(document)));
    },
    run: (sql, text, parameters, columns) => {
        const values = parameters.map((parameter) => sql.typed(driver.write(parameter), 705));
        const readers = columns.map((type) => driver.reader(type));
        return sql.unsafe(text, values, { prepare: true, simple: false }).parsers((_, index) => readers[index]).transform(false);
    },
}
