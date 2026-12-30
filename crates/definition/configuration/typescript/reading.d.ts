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

/** What a program reads by a form: the word of a scalar, or a record of fields such as those of `connectionFields`. */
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

type Read = <Form extends keyof Scalars | object>(app: string, entry: readonly [variable: string, form: Form], values?: Values) => Reading<Form>;

interface Decoding {
    readonly whole: (text: string, least: number, most: number) => number | undefined;
    readonly scalars: { readonly [Name in keyof Scalars]: { readonly expected: string; readonly parse: (text: string) => Scalars[Name] | undefined } };
    readonly decode: (values: Values, variable: string, form: keyof Scalars | object, absent?: unknown) => { readonly value: any; readonly faults: readonly string[] };
    readonly read: Read;
}

declare const process: { readonly env: Values };
