// Resources of app `fixture`, written by `zirbana generate`. Change the app's definition in place of this file.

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

export const resources = (values: Values = process.env): Resources => reader.read(values, ["", entries]);

export const getDatabase = (values: Values = process.env): RelationalDatabase =>
    reader.read(values, entries.database);

export const fixtures = {
    database: {
        request: {
            postgres: {},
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

type Reader = {
    readonly parsers: { readonly [Name in keyof Scalars]: Parser<Scalars[Name]> };
    readonly faults: (values: Values, entry: Entry) => readonly string[];
    readonly value: (values: Values, entry: Entry) => any;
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
    faults: (values, [variable, form]) => {
        if (typeof form === "object") {
            const entries = Object.values(form).filter((field) => typeof field !== "string");
            return entries.flatMap(([suffix, held]) => reader.faults(values, [variable + suffix, held]));
        }
        const text = values[variable];
        const [expected, parse] = reader.parsers[form];
        if (text === undefined) return [`${variable} is not set`];
        return parse(text) === undefined ? [`${variable} holds ${JSON.stringify(text)}, not ${expected}`] : [];
    },
    value: (values, [variable, form]) => {
        if (typeof form === "string") return reader.parsers[form][1](values[variable] ?? "");
        const fields = Object.entries(form).map(([name, field]) => {
            if (typeof field === "string") return { name, value: field, shown: field };
            const value = reader.value(values, [variable + field[0], field[1]]);
            return { name, value, shown: field[1] === "secret" ? "<hidden>" : value };
        });
        const held = Object.fromEntries(fields.map(({ name, value }) => [name, value]));
        const printed = { value: () => Object.fromEntries(fields.map(({ name, shown }) => [name, shown])) };
        const custom = Symbol.for("nodejs.util.inspect.custom");
        return Object.freeze(Object.defineProperties(held, { toJSON: printed, [custom]: printed }));
    },
    read: (values, entry) => {
        const faults = reader.faults(values, entry).join(", ");
        if (faults === "") return reader.value(values, entry);
        const command = `zirbana exec app:${app} -- <command>`;
        throw new Error(`app ${app} cannot read its resources: ${faults}: start it with \`${command}\``);
    },
};
