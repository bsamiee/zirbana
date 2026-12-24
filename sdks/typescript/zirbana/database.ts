// --- [RESOURCES] -----------------------------------------------------------------------

declare const process: { readonly env: Readonly<Record<string, string | undefined>> };

const sealed = <const Fields extends object>(
    fields: Fields, secret: readonly (keyof Fields)[]
) => {
    const confidential = new Set<PropertyKey>(secret);
    const redacted = (value: object) =>
        Object.fromEntries(Object.entries(value).map(([key, field]) => [key, confidential.has(key) ? "<hidden>" : field]));
    return Object.freeze(Object.defineProperties(fields, {
        toJSON: { value() { return redacted(fields); } },
        [Symbol.for("nodejs.util.inspect.custom")]: { value() { return redacted(fields); } },
    }));
};

type Readers = {
    readonly text: (name: string) => string;
    readonly port: (name: string) => number;
    readonly flag: (name: string) => boolean;
};

const reading = <Value>(
    values: Readonly<Record<string, string | undefined>>,
    decode: (source: Readers) => Value
): Value => {
    const refused: string[] = [];
    const lookup = (name: string) => {
        const value = Object.hasOwn(values, name) ? values[name] : undefined;
        if (value === undefined) refused.push(name + " is not set");
        return value;
    };
    const malformed = (name: string, value: string, form: string) => {
        refused.push(name + " holds " + JSON.stringify(value) + ", not " + form);
    };
    const text = (name: string): string => lookup(name) ?? "";
    const port = (name: string): number => {
        const value = lookup(name);
        const port = Number(value);
        if (value !== undefined && (!Number.isInteger(port) || port < 1 || port > 65535 || String(port) !== value)) malformed(name, value, "a port from 1 to 65535");
        return port;
    };
    const flag = (name: string): boolean => {
        const value = lookup(name);
        if (value !== undefined && value !== "true" && value !== "false") malformed(name, value, "true or false");
        return value === "true";
    };
    const found = decode({ text, port, flag });
    if (refused.length > 0) throw new Error("app fixture cannot read its resources: " + refused.join(", ") + ": start it with `zirbana exec app:fixture -- <command>`");
    return found;
};

export type RelationalDatabase = { readonly host: string;readonly port: number;readonly user: string;readonly password: string;readonly database: string;readonly url: string;readonly poolUrl: string;readonly readUrl: string;readonly tls: boolean; };

const decodeRelationalDatabase = (
    { flag, port, text }: Readers,
    prefix: string
): RelationalDatabase => (
    sealed({ ["host"]: text(prefix + "HOST"), ["port"]: port(prefix + "PORT"), ["user"]: text(prefix + "USER"), ["password"]: text(prefix + "PASSWORD"), ["database"]: text(prefix + "DATABASE"), ["url"]: text(prefix + "URL"), ["poolUrl"]: text(prefix + "POOL_URL"), ["readUrl"]: text(prefix + "READ_URL"), ["tls"]: flag(prefix + "TLS") }, ["password", "url", "poolUrl", "readUrl"])
);

export type Resources = { readonly "database": RelationalDatabase; };

export const getDatabase = (values: Readonly<Record<string, string | undefined>> = process.env): RelationalDatabase => reading(values, source => decodeRelationalDatabase(source, "ZIRBANA_DATABASE_"));

export const resources = (
    values: Readonly<Record<string, string | undefined>> = process.env
): Resources => reading(values, source => ({ ["database"]: decodeRelationalDatabase(source, "ZIRBANA_DATABASE_") }));

export const fixtures: { readonly "database": { readonly request: { readonly "postgres": { } }; readonly read: (values: Readonly<Record<string, string | undefined>>) => RelationalDatabase; }; } = {
    ["database"]: {
        request: {"postgres":{}},
        read: (values: Readonly<Record<string, string | undefined>>) => reading(values, source => decodeRelationalDatabase(source, ""))
    }
};
