// Resources of app `fixture`, written by `zirbana generate`. Change the app's definition in place of this file.
/* eslint-disable */

/** PostgreSQL database. */
export type RelationalDatabase = Parsed<typeof relationalDatabaseFields>;

const relationalDatabaseFields = {
    host: ["HOST", "text"],
    port: ["PORT", "port"],
    user: ["USER", "text"],
    password: ["PASSWORD", "secret"],
    database: ["DATABASE", "text"],
    /** Direct connection, for session state, `LISTEN` and advisory locks. */
    url: ["URL", "secret"],
    /** Connection through the transaction pool, for request handlers and workers. */
    poolUrl: ["POOL_URL", "secret"],
    /** Connection of a role that only reads, to the reader endpoint or the primary. */
    readUrl: ["READ_URL", "secret"],
    /** Whether the server proves its name with a certificate. */
    tls: ["TLS", "flag"],
} as const;

/** Resources and settings of app `fixture`. */
export type Resources = {
    readonly database: RelationalDatabase;
};

const entries = {
    database: ["ZIRBANA_DATABASE_", relationalDatabaseFields],
} as const;

/** Every resource and setting at once. An error names each variable that is missing or malformed. */
export const resources = (values: Values = process.env): Resources => reader.read(values, ["", entries]);

export const getDatabase = (values: Values = process.env): RelationalDatabase =>
    reader.read(values, entries.database);

/** Databases a test starts with `fixture` of the Zirbana SDK. */
export const fixtures = {
    database: {
        request: {
            postgres: {
                extensions: [],
                limits: {
                    reservedConnections: 1,
                },
                settings: {},
            },
        },
        read: (values: Values): RelationalDatabase => reader.read(values, ["", relationalDatabaseFields]),
    },
} as const;

type Values = Readonly<Record<string, string | undefined>>;

type Scalars = {
    readonly text: string;
    readonly secret: string;
    readonly port: number;
    readonly integer: number;
    readonly flag: boolean;
};

type Fields = { readonly [name: string]: string | Entry };

type Form = keyof Scalars | Fields;

type Entry<Of extends Form = Form> = readonly [variable: string, form: Of];

type Parsed<Of> = Of extends keyof Scalars
    ? Scalars[Of]
    : { readonly [Name in keyof Of]: Of[Name] extends Entry<infer Held> ? Parsed<Held> : Of[Name] };

type Parser<Held> = readonly [expected: string, parse: (text: string) => Held | undefined];

type Decoded = { readonly value?: any; readonly shown?: any; readonly faults: readonly string[] };

type Reader = {
    readonly parsers: { readonly [Name in keyof Scalars]: Parser<Scalars[Name]> };
    readonly decode: (values: Values, entry: Entry) => Decoded;
    readonly read: <Of extends Form>(values: Values, entry: Entry<Of>) => Parsed<Of>;
};

declare const process: { readonly env: Values };

const app = "fixture";

const reader: Reader = {
    parsers: {
        text: ["text", (text) => text],
        secret: ["text", (text) => text],
        port: [
            "a port from 1 to 65535",
            (text) => (/^[1-9]\d{0,4}$/u.test(text) && Number(text) < 65_536 ? Number(text) : undefined),
        ],
        integer: [
            "a whole number",
            (text) => (Number.isSafeInteger(Number(text)) && String(Number(text)) === text ? Number(text) : undefined),
        ],
        flag: ["true or false", (text) => text === "true" || (text === "false" ? false : undefined)],
    },
    decode: (values, [variable, form]) => {
        if (typeof form === "string") {
            const text = values[variable];
            if (text === undefined) return { faults: [`${variable} is not set`] };
            const [expected, parse] = reader.parsers[form];
            const value = parse(text);
            if (value === undefined) return { faults: [`${variable} holds ${JSON.stringify(text)}, not ${expected}`] };
            return { value, shown: form === "secret" ? "<hidden>" : value, faults: [] };
        }
        const fields = Object.entries(form).map(([name, field]) => {
            if (typeof field === "string") return { name, value: field, shown: field, faults: [] };
            return { name, ...reader.decode(values, [variable + field[0], field[1]]) };
        });
        const held = Object.fromEntries(fields.map(({ name, value }) => [name, value]));
        const printed = { value: () => Object.fromEntries(fields.map(({ name, shown }) => [name, shown])) };
        const custom = Symbol.for("nodejs.util.inspect.custom");
        const value = Object.freeze(Object.defineProperties(held, { toJSON: printed, [custom]: printed }));
        return { value, shown: value, faults: fields.flatMap(({ faults }) => faults) };
    },
    read: (values, entry) => {
        const { value, faults } = reader.decode(values, entry);
        if (faults.length === 0) return value;
        const isEnvironment = typeof process === "object" && values === process.env;
        const advice = isEnvironment ? `: start it with \`zirbana exec app:${app} -- <command>\`` : "";
        throw new Error(`app ${app} cannot read its resources: ${faults.join(", ")}${advice}`);
    },
};
