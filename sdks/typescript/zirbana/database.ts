// --- [RESOURCES] -----------------------------------------------------------------------

type Values = Readonly<Record<string, string | undefined>>;

type Form = "text" | "port" | "integer" | "flag" | Fields;

interface Fields {
    readonly [property: string]: string | readonly [variable: string, form: Form, hidden?: true];
}

interface Reader {
    readonly forms: Readonly<Record<Exclude<Form, Fields>, readonly [expected: string, parse: (value: string) => unknown]>>;
    readonly decode: (values: Values, refused: string[], name: string, form: Form) => any;
    readonly read: <Found>(app: string, values: Values, name: string, form: Form) => Found;
}

const reader: Reader = {
    forms: {
        text: ["text", (value) => value],
        port: ["a port from 1 to 65535", (value) => (/^[1-9]\d{0,4}$/u.test(value) && Number(value) < 65_536 ? Number(value) : undefined)],
        integer: ["a whole number", (value) => (Number.isSafeInteger(Number(value)) && String(Number(value)) === value ? Number(value) : undefined)],
        flag: ["true or false", (value) => value === "true" || (value === "false" ? false : undefined)],
    },
    decode: (values, refused, name, form) => {
        if (typeof form === "string") {
            const value = Object.hasOwn(values, name) ? values[name] : undefined;
            const [expected, parse] = reader.forms[form];
            const found = value === undefined ? undefined : parse(value);
            if (found === undefined) refused.push(value === undefined ? `${name} is not set` : `${name} holds ${JSON.stringify(value)}, not ${expected}`);
            return found;
        }
        const rows = Object.entries(form);
        const fields = Object.fromEntries(rows.map(([property, row]) => [property, typeof row === "string" ? row : reader.decode(values, refused, name + row[0], row[1])]));
        const hidden = new Set(rows.filter(([, row]) => typeof row !== "string" && row[2]).map(([property]) => property));
        const printed = { value: () => Object.fromEntries(Object.entries(fields).map(([property, field]) => [property, hidden.has(property) ? "<hidden>" : field])) };
        return Object.freeze(Object.defineProperties(fields, { toJSON: printed, [Symbol.for("nodejs.util.inspect.custom")]: printed }));
    },
    read: (app, values, name, form) => {
        const refused = new Array();
        const found = reader.decode(values, refused, name, form);
        if (refused.length > 0) throw new Error(`app ${app} cannot read its resources: ${refused.join(", ")}: start it with \`zirbana exec app:${app} -- <command>\``);
        return found;
    },
};

declare const process: { readonly env: Values };

export type RelationalDatabase = {
    readonly host: string;
    readonly port: number;
    readonly user: string;
    readonly password: string;
    readonly database: string;
    readonly url: string;
    readonly poolUrl: string;
    readonly readUrl: string;
    readonly tls: boolean;
};

const relationalDatabaseFields: Fields = {
    host: ["HOST", "text"],
    port: ["PORT", "port"],
    user: ["USER", "text"],
    password: ["PASSWORD", "text", true],
    database: ["DATABASE", "text"],
    url: ["URL", "text", true],
    poolUrl: ["POOL_URL", "text", true],
    readUrl: ["READ_URL", "text", true],
    tls: ["TLS", "flag"],
};

export type Resources = {
    readonly database: RelationalDatabase;
};

export const getDatabase = (values: Values = process.env): RelationalDatabase => reader.read("fixture", values, "ZIRBANA_DATABASE_", relationalDatabaseFields);

export const resources = (values: Values = process.env): Resources => reader.read("fixture", values, "ZIRBANA_", {
    database: ["DATABASE_", relationalDatabaseFields],
});

export const fixtures = {
    database: { request: {"postgres":{}}, read: (values: Values): RelationalDatabase => reader.read("fixture", values, "", relationalDatabaseFields) },
} as const;
