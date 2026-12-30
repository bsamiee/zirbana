// Written by `cargo xtask generate` from `crates/definition/project/resource/connection.rs`. Change that file in place of this one.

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

declare const carried: unique symbol;

/** PostgreSQL database. */
export interface RelationalDatabase {
    readonly host: string;
    readonly port: number;
    readonly user: string;
    readonly password: string;
    readonly database: string;
    /** Direct connection, for session state, `LISTEN` and advisory locks. */
    readonly url: string;
    /** Connection through the transaction pool, for request handlers and workers. */
    readonly poolUrl: string;
    /** Connection of a role that only reads, to the reader endpoint or the primary. */
    readonly readUrl: string;
    /** Whether the server proves its name with a certificate. */
    readonly tls: boolean;
    /** File of the certificate authority to trust the server by. Absent without TLS, or when the system trusts the certificate. */
    readonly authority: string | null;
}

/** Bucket behind the S3 API. */
export interface ObjectStorage {
    readonly endpoint: string;
    readonly region: string;
    readonly bucket: string;
    readonly accessKeyId: string;
    readonly secretAccessKey: string;
    /** Whether the server proves its name with a certificate. */
    readonly tls: boolean;
    /** File of the certificate authority to trust the server by. Absent without TLS, or when the system trusts the certificate. */
    readonly authority: string | null;
    readonly forcePathStyle: boolean;
    /** When an S3 client sends a checksum, `WHEN_REQUIRED` or `WHEN_SUPPORTED`. */
    readonly requestChecksumCalculation: string;
}

/** Keys and channels of a cache, which can evict them. */
export interface Cache {
    readonly host: string;
    readonly port: number;
    readonly user: string;
    readonly password: string;
    /** Start of every key and channel this app can use. */
    readonly prefix: string;
    readonly url: string;
    /** Whether the server proves its name with a certificate. */
    readonly tls: boolean;
    /** File of the certificate authority to trust the server by. Absent without TLS, or when the system trusts the certificate. */
    readonly authority: string | null;
}

/** Keys and channels that stay until they are deleted or expire. */
export interface KeyValue {
    readonly host: string;
    readonly port: number;
    readonly user: string;
    readonly password: string;
    /** Start of every key and channel this app can use. */
    readonly prefix: string;
    readonly url: string;
    /** Whether the server proves its name with a certificate. */
    readonly tls: boolean;
    /** File of the certificate authority to trust the server by. Absent without TLS, or when the system trusts the certificate. */
    readonly authority: string | null;
}

/** Queue of this app alone, which sends and receives. */
export interface Queue<in out Message = Payload> {
    /** Service that holds the messages, such as `postgres`. */
    readonly store: string;
    /** Direct connection, for session state, `LISTEN` and advisory locks. */
    readonly url: string;
    /** Connection through the transaction pool, for request handlers and workers. */
    readonly poolUrl: string;
    readonly name: string;
    /** Whether the server proves its name with a certificate. */
    readonly tls: boolean;
    readonly role: "private";
    /** JSON Schema of its messages. Absent where the definition declares none. */
    readonly message?: MessageSchema<Message>;
    /** Type of its messages alone, never a value. */
    readonly [carried]?: (message: Message) => Message;
}

/** Queue this app sends to and another app receives from. */
export interface QueueSender<in Message = Payload> {
    /** Service that holds the messages, such as `postgres`. */
    readonly store: string;
    /** Direct connection, for session state, `LISTEN` and advisory locks. */
    readonly url: string;
    /** Connection through the transaction pool, for request handlers and workers. */
    readonly poolUrl: string;
    readonly name: string;
    /** Whether the server proves its name with a certificate. */
    readonly tls: boolean;
    readonly role: "sender";
    /** JSON Schema of its messages. Absent where the definition declares none. */
    readonly message?: MessageSchema<Message>;
    /** Type of its messages alone, never a value. */
    readonly [carried]?: (message: Message) => void;
}

/** Queue this app receives from. */
export interface QueueReceiver<out Message = Payload> {
    /** Service that holds the messages, such as `postgres`. */
    readonly store: string;
    /** Direct connection, for session state, `LISTEN` and advisory locks. */
    readonly url: string;
    /** Connection through the transaction pool, for request handlers and workers. */
    readonly poolUrl: string;
    readonly name: string;
    /** Whether the server proves its name with a certificate. */
    readonly tls: boolean;
    readonly role: "receiver";
    /** JSON Schema of its messages. Absent where the definition declares none. */
    readonly message?: MessageSchema<Message>;
    /** Type of its messages alone, never a value. */
    readonly [carried]?: () => Message;
}

/** Event stream this app publishes and subscribes to. */
export interface Stream<in out Message = Payload> {
    /** Service that holds the messages, such as `postgres`. */
    readonly store: string;
    /** Direct connection, for session state, `LISTEN` and advisory locks. */
    readonly url: string;
    /** Connection through the transaction pool, for request handlers and workers. */
    readonly poolUrl: string;
    readonly name: string;
    /** Name of this app, which starts the name of each of its subscriptions. */
    readonly app: string;
    /** Whether the server proves its name with a certificate. */
    readonly tls: boolean;
    /** JSON Schema of its messages. Absent where the definition declares none. */
    readonly message?: MessageSchema<Message>;
    /** Type of its messages alone, never a value. */
    readonly [carried]?: (message: Message) => Message;
}

/** Identity provider whose tokens this app verifies. */
export interface Identity {
    readonly issuer: string;
    readonly discoveryUrl: string;
    readonly jwksUrl: string;
    /** Value the `aud` claim of a token must hold. */
    readonly audience: string;
    /** Whether the server proves its name with a certificate. */
    readonly tls: boolean;
}

/** Identity provider that signs users in to this app, which holds no secret. */
export interface IdentityPublicClient {
    readonly issuer: string;
    readonly discoveryUrl: string;
    readonly jwksUrl: string;
    /** Value the `aud` claim of a token must hold. */
    readonly audience: string;
    /** Whether the server proves its name with a certificate. */
    readonly tls: boolean;
    readonly clientId: string;
    readonly callback: string;
    readonly role: "public-client";
}

/** Identity provider that signs users in to this app. */
export interface IdentityConfidentialClient {
    readonly issuer: string;
    readonly discoveryUrl: string;
    readonly jwksUrl: string;
    /** Value the `aud` claim of a token must hold. */
    readonly audience: string;
    /** Whether the server proves its name with a certificate. */
    readonly tls: boolean;
    readonly clientId: string;
    readonly clientSecret: string;
    readonly callback: string;
    /** Scopes to request, separated by spaces. */
    readonly scopes: string;
    readonly role: "confidential-client";
}

/** Process of another app. */
export interface Process {
    readonly host: string;
    readonly port: number;
    readonly url: string;
    /** Whether the server proves its name with a certificate. */
    readonly tls: boolean;
    /** File of the certificate authority to trust the server by. Absent without TLS, or when the system trusts the certificate. */
    readonly authority: string | null;
}

/** Process of an app that runs for a test. */
export interface Endpoint {
    readonly host: string;
    readonly port: number;
    readonly url: string;
    /** Whether the server proves its name with a certificate. */
    readonly tls: boolean;
    /** File of the certificate authority to trust the server by. Absent without TLS, or when the system trusts the certificate. */
    readonly authority: string | null;
    /** Address with a host name of its own, which keeps its cookies apart from those of another lease. */
    readonly publicUrl: string;
}

export type Sender<Message = Payload> = Queue<Message> | QueueSender<Message> | Stream<Message>;

export type Receiver<Message = Payload> = Queue<Message> | QueueReceiver<Message>;

export type Subscriber<Message = Payload> = Stream<Message>;

/** What a caller states beside the input of a call. */
export interface CallOptions {
    /** Ends the call and the stream it answers with. Both fail with the reason of the signal. */
    readonly signal?: AbortSignal | undefined;
    /** Headers beside those of the description, such as `authorization`. They replace the client's own of the same name. */
    readonly headers?: ConstructorParameters<typeof Headers>[0] | undefined;
}

type Digit = 0 | 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 | 9;

/** Every status of a class, such as 500 to 599 for `StatusCode<5>`. */
export type StatusCode<Class extends 1 | 2 | 3 | 4 | 5 = 1 | 2 | 3 | 4 | 5> =
    `${Class}${Digit}${Digit}` extends infer Text ? Text extends `${infer Status extends number}` ? Status : never : never;

/** Answer to an operation whose description has more than one successful status. */
export interface Answer<Status extends number = number, Body = unknown> {
    readonly status: Status;
    readonly body: Body;
}

/** Server-sent event of a name that the description lists. Where it lists none, events of every name have this form. */
export interface ServerSentEvent<Name extends string = string, Data = unknown> {
    /** Name that the server gave the event, else `message`. */
    readonly event: Name;
    /** Last ID that the server sent, or empty text. */
    readonly id: string;
    readonly data: Data;
}

/** Server-sent event of a name that the description does not list, such as one of a newer server. */
export interface UnrecognizedEvent<Data = string> {
    readonly event?: never;
    /** Name that the server gave the event, else `message`. */
    readonly name: string;
    /** Last ID that the server sent, or empty text. */
    readonly id: string;
    readonly data: Data;
}

/** Error of a call whose answer is no result. `body` has the documented type. For any other answer it is the JSON, else the text, that arrived. */
export interface Failure<Operation extends string = string, Status extends number = number, Body = unknown> extends Error {
    readonly operation: Operation;
    readonly status: Status;
    readonly headers: Headers;
    readonly body: Body;
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const decoding = {
    whole: (text, least, most) => {
        const value = Number(text);
        return Number.isInteger(value) && value >= least && value <= most && String(value) === text ? value : undefined;
    },
    scalars: {
        text: { expected: "text", parse: (text) => text },
        secret: { expected: "text", parse: (text) => text },
        port: { expected: "a port from 1 to 65535", parse: (text) => decoding.whole(text, 1, 65_535) },
        integer: { expected: "a whole number", parse: (text) => decoding.whole(text, Number.MIN_SAFE_INTEGER, Number.MAX_SAFE_INTEGER) },
        flag: { expected: "true or false", parse: (text) => text === "true" || (text === "false" ? false : undefined) },
    },
    decode: (values, variable, form, absent) => {
        if (typeof form === "object") {
            const prefix = variable && `${variable}_`;
            const fields = Object.entries(form).map(([name, field]) =>
                Array.isArray(field) ? { name, part: field[1], ...decoding.decode(values, prefix + field[0], field[1], field[2]) } : { name, part: undefined, value: field, faults: [] });
            const properties = fields.map(({ name, part, value }) => [name, part === "secret" ? { get: () => value } : { enumerable: true, value }]);
            return { value: Object.freeze(Object.defineProperties({}, Object.fromEntries(properties))), faults: fields.flatMap(({ faults }) => faults) };
        }
        const text = values[variable];
        if (text === undefined) return { value: absent, faults: absent === undefined ? [`${variable} is not set`] : [] };
        const { expected, parse } = decoding.scalars[form];
        const value = parse(text);
        return value === undefined ? { value: absent, faults: [`${variable} holds ${JSON.stringify(text)}, not ${expected}`] } : { value, faults: [] };
    },
    read: (app, [variable, form], values) => {
        const { value, faults } = decoding.decode(values ?? process.env, variable, form);
        if (faults.length === 0) return value;
        const advice = values === undefined ? `: start it with \`zirbana exec app:${app} -- <command>\`` : "";
        throw new Error(`app ${app} cannot read its resources: ${faults.join(", ")}${advice}`);
    },
} as Decoding;

/** Reads a value or connection of an app by its form. An error names each variable that is missing or malformed. */
export const read: Read = decoding.read;

/** Fields of `RelationalDatabase`, as `read` takes them. */
export const relationalDatabaseFields = {
    host: ["HOST", "text"],
    port: ["PORT", "port"],
    user: ["USER", "text"],
    password: ["PASSWORD", "secret"],
    database: ["DATABASE", "text"],
    url: ["URL", "secret"],
    poolUrl: ["POOL_URL", "secret"],
    readUrl: ["READ_URL", "secret"],
    tls: ["TLS", "flag"],
    authority: ["AUTHORITY", "text", null],
} as const;

/** Fields of `ObjectStorage`, as `read` takes them. */
export const objectStorageFields = {
    endpoint: ["ENDPOINT", "text"],
    region: ["REGION", "text"],
    bucket: ["BUCKET", "text"],
    accessKeyId: ["ACCESS_KEY_ID", "text"],
    secretAccessKey: ["SECRET_ACCESS_KEY", "secret"],
    tls: ["TLS", "flag"],
    authority: ["AUTHORITY", "text", null],
    forcePathStyle: ["FORCE_PATH_STYLE", "flag"],
    requestChecksumCalculation: ["REQUEST_CHECKSUM_CALCULATION", "text"],
} as const;

/** Fields of `Cache`, as `read` takes them. */
export const cacheFields = {
    host: ["HOST", "text"],
    port: ["PORT", "port"],
    user: ["USER", "text"],
    password: ["PASSWORD", "secret"],
    prefix: ["PREFIX", "text"],
    url: ["URL", "secret"],
    tls: ["TLS", "flag"],
    authority: ["AUTHORITY", "text", null],
} as const;

/** Fields of `KeyValue`, as `read` takes them. */
export const keyValueFields = {
    host: ["HOST", "text"],
    port: ["PORT", "port"],
    user: ["USER", "text"],
    password: ["PASSWORD", "secret"],
    prefix: ["PREFIX", "text"],
    url: ["URL", "secret"],
    tls: ["TLS", "flag"],
    authority: ["AUTHORITY", "text", null],
} as const;

/** Fields of `Queue`, as `read` takes them. */
export const queueFields = {
    store: ["STORE", "text"],
    url: ["URL", "secret"],
    poolUrl: ["POOL_URL", "secret"],
    name: ["NAME", "text"],
    tls: ["TLS", "flag"],
    role: "private",
} as const;

/** Fields of `QueueSender`, as `read` takes them. */
export const queueSenderFields = {
    store: ["STORE", "text"],
    url: ["URL", "secret"],
    poolUrl: ["POOL_URL", "secret"],
    name: ["NAME", "text"],
    tls: ["TLS", "flag"],
    role: "sender",
} as const;

/** Fields of `QueueReceiver`, as `read` takes them. */
export const queueReceiverFields = {
    store: ["STORE", "text"],
    url: ["URL", "secret"],
    poolUrl: ["POOL_URL", "secret"],
    name: ["NAME", "text"],
    tls: ["TLS", "flag"],
    role: "receiver",
} as const;

/** Fields of `Stream`, as `read` takes them. */
export const streamFields = {
    store: ["STORE", "text"],
    url: ["URL", "secret"],
    poolUrl: ["POOL_URL", "secret"],
    name: ["NAME", "text"],
    app: ["APP", "text"],
    tls: ["TLS", "flag"],
} as const;

/** Fields of `Identity`, as `read` takes them. */
export const identityFields = {
    issuer: ["ISSUER", "text"],
    discoveryUrl: ["DISCOVERY_URL", "text"],
    jwksUrl: ["JWKS_URL", "text"],
    audience: ["AUDIENCE", "text"],
    tls: ["TLS", "flag"],
} as const;

/** Fields of `IdentityPublicClient`, as `read` takes them. */
export const identityPublicClientFields = {
    issuer: ["ISSUER", "text"],
    discoveryUrl: ["DISCOVERY_URL", "text"],
    jwksUrl: ["JWKS_URL", "text"],
    audience: ["AUDIENCE", "text"],
    tls: ["TLS", "flag"],
    clientId: ["CLIENT_ID", "text"],
    callback: ["CALLBACK", "text"],
    role: "public-client",
} as const;

/** Fields of `IdentityConfidentialClient`, as `read` takes them. */
export const identityConfidentialClientFields = {
    issuer: ["ISSUER", "text"],
    discoveryUrl: ["DISCOVERY_URL", "text"],
    jwksUrl: ["JWKS_URL", "text"],
    audience: ["AUDIENCE", "text"],
    tls: ["TLS", "flag"],
    clientId: ["CLIENT_ID", "text"],
    clientSecret: ["CLIENT_SECRET", "secret"],
    callback: ["CALLBACK", "text"],
    scopes: ["SCOPES", "text"],
    role: "confidential-client",
} as const;

/** Fields of `Process`, as `read` takes them. */
export const processFields = {
    host: ["HOST", "text"],
    port: ["PORT", "port"],
    url: ["URL", "text"],
    tls: ["TLS", "flag"],
    authority: ["AUTHORITY", "text", null],
} as const;

/** Fields of `Endpoint`, as `read` takes them. */
export const endpointFields = {
    host: ["HOST", "text"],
    port: ["PORT", "port"],
    url: ["URL", "text"],
    tls: ["TLS", "flag"],
    authority: ["AUTHORITY", "text", null],
    publicUrl: ["PUBLIC_URL", "text"],
} as const;

/** Fields of the connection that each word of a request gives, such as `postgres`. */
export const connectionFields: {
    readonly postgres: typeof relationalDatabaseFields;
    readonly bucket: typeof objectStorageFields;
    readonly cache: typeof cacheFields;
    readonly kv: typeof keyValueFields;
    readonly queue: typeof queueFields;
    readonly receive: typeof queueFields;
    readonly stream: typeof streamFields;
} = {
    postgres: relationalDatabaseFields,
    bucket: objectStorageFields,
    cache: cacheFields,
    kv: keyValueFields,
    queue: queueFields,
    receive: queueFields,
    stream: streamFields,
};
