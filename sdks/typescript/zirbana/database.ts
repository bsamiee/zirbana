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
    database: ["ZIRBANA_DATABASE", relationalDatabaseFields],
} as const;

/** Every resource and setting at once. An error names each variable that is missing or malformed. */
export const resources = (values: Values = process.env): Resources => read("fixture", values, ["", entries]);

export const getDatabase = (values: Values = process.env): RelationalDatabase => read("fixture", values, entries.database);

/** Databases a test starts with `fixture` of the Zirbana SDK. */
export const fixtures = {
    database: {
        request: {
          "postgres": {
            "extensions": [],
            "limits": {
              "reservedConnections": 1
            },
            "settings": {}
          }
        },
        read: (values: Values): RelationalDatabase => read("fixture", values, ["", relationalDatabaseFields]),
    },
} as const;

type Values = Readonly<Record<string, string | undefined>>;

type Scalars = { text: string; secret: string; port: number; integer: number; flag: boolean };

type Entry = readonly [variable: string, form: keyof Scalars | { readonly [name: string]: string | Entry }];

type Parsed<Form> = Form extends keyof Scalars
    ? Scalars[Form]
    : { readonly [Name in keyof Form]: Form[Name] extends readonly [string, infer Held] ? Parsed<Held> : Form[Name] };

type Decode = (values: Values, faults: string[], entry: Entry) => any;
type Read = (app: string, values: Values, entry: Entry) => any;

declare const process: { readonly env: Values };

const decode: Decode = (values, faults, [variable, form]) => {
    if (typeof form !== "string") {
        const prefix = variable && `${variable}_`;
        const fields = Object.entries(form).map(([name, field]) => {
            const value = typeof field === "string" ? field : decode(values, faults, [prefix + field[0], field[1]]);
            return { name, value, shown: field[1] === "secret" ? "<hidden>" : value };
        });
        const held = Object.fromEntries(fields.map(({ name, value }) => [name, value]));
        const printed = { value: () => Object.fromEntries(fields.map(({ name, shown }) => [name, shown])) };
        const custom = Symbol.for("nodejs.util.inspect.custom");
        return Object.freeze(Object.defineProperties(held, { toJSON: printed, [custom]: printed }));
    }
    const text = values[variable];
    if (text === undefined) return void faults.push(`${variable} is not set`);
    const number = Number(text);
    const [expected, value] = {
        text: ["text", text],
        secret: ["text", text],
        port: ["a port from 1 to 65535", /^[1-9]\d{0,4}$/u.test(text) && number < 65_536 ? number : undefined],
        integer: ["a whole number", Number.isSafeInteger(number) && String(number) === text ? number : undefined],
        flag: ["true or false", text === "true" || (text === "false" ? false : undefined)],
    }[form];
    if (value === undefined) faults.push(`${variable} holds ${JSON.stringify(text)}, not ${expected}`);
    return value;
};

const read: Read = (app, values, entry) => {
    const faults = new Array();
    const found = decode(values, faults, entry);
    if (faults.length === 0) return found;
    const isEnvironment = typeof process === "object" && values === process.env;
    const advice = isEnvironment ? `: start it with \`zirbana exec app:${app} -- <command>\`` : "";
    throw new Error(`app ${app} cannot read its resources: ${faults.join(", ")}${advice}`);
};
