// --- [TYPES] ---------------------------------------------------------------------------

/** Variables of a program by name, such as `process.env`. */
export type Values = Readonly<Record<string, string | undefined>>;

/** What JSON can hold, with `bigint` for integers outside the safe `number` range. */
export type Payload = object | string | number | bigint | boolean | null;

/** JSON Schema that a definition declares for the messages of a queue or stream. `_Message` is the type of the values it accepts. */
export interface MessageSchema<_Message = Payload> {
    readonly [keyword: string]: unknown;
}

interface Scalars {
    readonly text: string;
    readonly secret: string;
    readonly port: number;
    readonly integer: number;
    readonly flag: boolean;
}

/** What a program reads by a form: the word of a scalar, or a record of fields such as `relationalDatabaseFields`. */
export type Reading<Form> = Form extends keyof Scalars ? Scalars[Form] : {
    readonly [Name in keyof Form]:
        Form[Name] extends readonly [string, infer Part, infer Absent] ? Reading<Part> | Absent
        : Form[Name] extends readonly [string, infer Part] ? Reading<Part>
        : Form[Name];
};

/** Resource a test leases with `fixture` of `zirbana/testing`. */
export interface Fixture<Resource> {
    /** Name of the resource or process in the definition. */
    readonly key: string;
    /** What the definition asks for, with folders from the definition's folder. */
    readonly request: object;
    /** Makes the connection from what the engine answers, such as `HOST` and `PORT`. */
    readonly read: (values: Values) => Resource;
    /** What the definition states about the servers of a development computer. */
    readonly local?: object;
}

type Parsed<Value> = { readonly value: Value } | { readonly expected: string };

type Parsers = {
    readonly [Name in keyof Scalars]: (text: string) => Name extends "text" | "secret" ? { readonly value: string } : Parsed<Scalars[Name]>;
};

type ParseWhole = (text: string, least: number, most: number, expected: string) => Parsed<number>;

type Decode = (values: Values, variable: string, form: keyof Scalars | object, absent?: unknown) => { readonly value: any; readonly faults: readonly string[] };

type Read = <Form extends keyof Scalars | object>(app: string, entry: readonly [variable: string, form: Form], values?: Values) => Reading<Form>;

declare const process: { readonly env: Values };

// --- [OPERATIONS] ----------------------------------------------------------------------

const parseWhole: ParseWhole = (text, least, most, expected) => {
    const value = Number(text);
    return Number.isInteger(value) && value >= least && value <= most && String(value) === text ? { value } : { expected };
};

const parsers: Parsers = {
    text: (text) => ({ value: text }),
    secret: (text) => ({ value: text }),
    port: (text) => parseWhole(text, 1, 65_535, "a port from 1 to 65535"),
    integer: (text) => parseWhole(text, Number.MIN_SAFE_INTEGER, Number.MAX_SAFE_INTEGER, "a whole number"),
    flag: (text) => text === "true" || text === "false" ? { value: text === "true" } : { expected: "true or false" },
};

const decode: Decode = (values, variable, form, absent) => {
    if (typeof form === "object") {
        const prefix = variable && `${variable}_`;
        const fields = Object.entries(form).map(([name, field]) =>
            Array.isArray(field) ? { name, part: field[1], ...decode(values, prefix + field[0], field[1], field[2]) } : { name, part: undefined, value: field, faults: [] });
        const properties = fields.map(({ name, part, value }) => [name, part === "secret" ? { get: () => value } : { enumerable: true, value }]);
        return { value: Object.freeze(Object.defineProperties({}, Object.fromEntries(properties))), faults: fields.flatMap(({ faults }) => faults) };
    }
    const text = values[variable];
    if (text === undefined) return { value: absent, faults: absent === undefined ? [`${variable} is not set`] : [] };
    const parsed = parsers[form](text);
    return "value" in parsed ? { value: parsed.value, faults: [] } : { value: absent, faults: [`${variable} holds ${JSON.stringify(text)}, not ${parsed.expected}`] };
};

const read: Read = (app, [variable, form], values) => {
    const { value, faults } = decode(values ?? process.env, variable, form);
    if (faults.length === 0) return value;
    const advice = values === undefined ? `: start it with \`zirbana exec app:${app} -- <command>\`` : "";
    throw new Error(`app ${app} cannot read its resources: ${faults.join(", ")}${advice}`);
};
