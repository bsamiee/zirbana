// Written by `cargo xtask generate` from `crates/definition/project/resource/connection.rs`. Change that file in place of this one.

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

declare const carried: unique symbol;

/** Fields of `RelationalDatabase`, as `read` takes them. */
export const relationalDatabaseFields = {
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
    /** File of the certificate authority to trust the server by. Absent without TLS, or when the system trusts the certificate. */
    authority: ["AUTHORITY", "text", null],
} as const;

/** PostgreSQL database. */
export type RelationalDatabase = Reading<typeof relationalDatabaseFields>;

/** Fields of `ObjectStorage`, as `read` takes them. */
export const objectStorageFields = {
    endpoint: ["ENDPOINT", "text"],
    region: ["REGION", "text"],
    bucket: ["BUCKET", "text"],
    accessKeyId: ["ACCESS_KEY_ID", "text"],
    secretAccessKey: ["SECRET_ACCESS_KEY", "secret"],
    /** Whether the server proves its name with a certificate. */
    tls: ["TLS", "flag"],
    /** File of the certificate authority to trust the server by. Absent without TLS, or when the system trusts the certificate. */
    authority: ["AUTHORITY", "text", null],
    forcePathStyle: ["FORCE_PATH_STYLE", "flag"],
    /** When an S3 client sends a checksum, `WHEN_REQUIRED` or `WHEN_SUPPORTED`. */
    requestChecksumCalculation: ["REQUEST_CHECKSUM_CALCULATION", "text"],
} as const;

/** Bucket behind the S3 API. */
export type ObjectStorage = Reading<typeof objectStorageFields>;

/** Fields of `Cache`, as `read` takes them. */
export const cacheFields = {
    host: ["HOST", "text"],
    port: ["PORT", "port"],
    user: ["USER", "text"],
    password: ["PASSWORD", "secret"],
    /** Start of every key and channel this app can use. */
    prefix: ["PREFIX", "text"],
    url: ["URL", "secret"],
    /** Whether the server proves its name with a certificate. */
    tls: ["TLS", "flag"],
    /** File of the certificate authority to trust the server by. Absent without TLS, or when the system trusts the certificate. */
    authority: ["AUTHORITY", "text", null],
} as const;

/** Keys and channels of a cache, which can evict them. */
export type Cache = Reading<typeof cacheFields>;

/** Fields of `KeyValue`, as `read` takes them. */
export const keyValueFields = {
    host: ["HOST", "text"],
    port: ["PORT", "port"],
    user: ["USER", "text"],
    password: ["PASSWORD", "secret"],
    /** Start of every key and channel this app can use. */
    prefix: ["PREFIX", "text"],
    url: ["URL", "secret"],
    /** Whether the server proves its name with a certificate. */
    tls: ["TLS", "flag"],
    /** File of the certificate authority to trust the server by. Absent without TLS, or when the system trusts the certificate. */
    authority: ["AUTHORITY", "text", null],
} as const;

/** Keys and channels that stay until they are deleted or expire. */
export type KeyValue = Reading<typeof keyValueFields>;

/** Fields of `Queue`, as `read` takes them. */
export const queueFields = {
    /** Service that holds the messages, such as `postgres`. */
    store: ["STORE", "text"],
    /** Direct connection, for session state, `LISTEN` and advisory locks. */
    url: ["URL", "secret"],
    /** Connection through the transaction pool, for request handlers and workers. */
    poolUrl: ["POOL_URL", "secret"],
    name: ["NAME", "text"],
    /** Whether the server proves its name with a certificate. */
    tls: ["TLS", "flag"],
    role: "private",
} as const;

/** Queue of this app alone, which sends and receives. */
export interface Queue<in out Message = Payload> extends Reading<typeof queueFields> {
    /** JSON Schema of its messages. Absent where the definition declares none. */
    readonly message?: MessageSchema<Message>;
    /** Type of its messages alone, never a value. */
    readonly [carried]?: (message: Message) => Message;
}

/** Fields of `QueueSender`, as `read` takes them. */
export const queueSenderFields = {
    /** Service that holds the messages, such as `postgres`. */
    store: ["STORE", "text"],
    /** Direct connection, for session state, `LISTEN` and advisory locks. */
    url: ["URL", "secret"],
    /** Connection through the transaction pool, for request handlers and workers. */
    poolUrl: ["POOL_URL", "secret"],
    name: ["NAME", "text"],
    /** Whether the server proves its name with a certificate. */
    tls: ["TLS", "flag"],
    role: "sender",
} as const;

/** Queue this app sends to and another app receives from. */
export interface QueueSender<in Message = Payload> extends Reading<typeof queueSenderFields> {
    /** JSON Schema of its messages. Absent where the definition declares none. */
    readonly message?: MessageSchema<Message>;
    /** Type of its messages alone, never a value. */
    readonly [carried]?: (message: Message) => void;
}

/** Fields of `QueueReceiver`, as `read` takes them. */
export const queueReceiverFields = {
    /** Service that holds the messages, such as `postgres`. */
    store: ["STORE", "text"],
    /** Direct connection, for session state, `LISTEN` and advisory locks. */
    url: ["URL", "secret"],
    /** Connection through the transaction pool, for request handlers and workers. */
    poolUrl: ["POOL_URL", "secret"],
    name: ["NAME", "text"],
    /** Whether the server proves its name with a certificate. */
    tls: ["TLS", "flag"],
    role: "receiver",
} as const;

/** Queue this app receives from. */
export interface QueueReceiver<out Message = Payload> extends Reading<typeof queueReceiverFields> {
    /** JSON Schema of its messages. Absent where the definition declares none. */
    readonly message?: MessageSchema<Message>;
    /** Type of its messages alone, never a value. */
    readonly [carried]?: () => Message;
}

/** Fields of `Stream`, as `read` takes them. */
export const streamFields = {
    /** Service that holds the messages, such as `postgres`. */
    store: ["STORE", "text"],
    /** Direct connection, for session state, `LISTEN` and advisory locks. */
    url: ["URL", "secret"],
    /** Connection through the transaction pool, for request handlers and workers. */
    poolUrl: ["POOL_URL", "secret"],
    name: ["NAME", "text"],
    /** Name of this app, which starts the name of each of its subscriptions. */
    app: ["APP", "text"],
    /** Whether the server proves its name with a certificate. */
    tls: ["TLS", "flag"],
} as const;

/** Event stream this app publishes and subscribes to. */
export interface Stream<in out Message = Payload> extends Reading<typeof streamFields> {
    /** JSON Schema of its messages. Absent where the definition declares none. */
    readonly message?: MessageSchema<Message>;
    /** Type of its messages alone, never a value. */
    readonly [carried]?: (message: Message) => Message;
}

/** Fields of `Identity`, as `read` takes them. */
export const identityFields = {
    issuer: ["ISSUER", "text"],
    discoveryUrl: ["DISCOVERY_URL", "text"],
    jwksUrl: ["JWKS_URL", "text"],
    /** Value the `aud` claim of a token must hold. */
    audience: ["AUDIENCE", "text"],
    /** Whether the server proves its name with a certificate. */
    tls: ["TLS", "flag"],
} as const;

/** Identity provider whose tokens this app verifies. */
export type Identity = Reading<typeof identityFields>;

/** Fields of `IdentityPublicClient`, as `read` takes them. */
export const identityPublicClientFields = {
    issuer: ["ISSUER", "text"],
    discoveryUrl: ["DISCOVERY_URL", "text"],
    jwksUrl: ["JWKS_URL", "text"],
    /** Value the `aud` claim of a token must hold. */
    audience: ["AUDIENCE", "text"],
    /** Whether the server proves its name with a certificate. */
    tls: ["TLS", "flag"],
    clientId: ["CLIENT_ID", "text"],
    callback: ["CALLBACK", "text"],
    role: "public-client",
} as const;

/** Identity provider that signs users in to this app, which holds no secret. */
export type IdentityPublicClient = Reading<typeof identityPublicClientFields>;

/** Fields of `IdentityConfidentialClient`, as `read` takes them. */
export const identityConfidentialClientFields = {
    issuer: ["ISSUER", "text"],
    discoveryUrl: ["DISCOVERY_URL", "text"],
    jwksUrl: ["JWKS_URL", "text"],
    /** Value the `aud` claim of a token must hold. */
    audience: ["AUDIENCE", "text"],
    /** Whether the server proves its name with a certificate. */
    tls: ["TLS", "flag"],
    clientId: ["CLIENT_ID", "text"],
    clientSecret: ["CLIENT_SECRET", "secret"],
    callback: ["CALLBACK", "text"],
    /** Scopes to request, separated by spaces. */
    scopes: ["SCOPES", "text"],
    role: "confidential-client",
} as const;

/** Identity provider that signs users in to this app. */
export type IdentityConfidentialClient = Reading<typeof identityConfidentialClientFields>;

/** Fields of `Process`, as `read` takes them. */
export const processFields = {
    host: ["HOST", "text"],
    port: ["PORT", "port"],
    url: ["URL", "text"],
} as const;

/** Process of another app. */
export type Process = Reading<typeof processFields>;

/** Fields of `Endpoint`, as `read` takes them. */
export const endpointFields = {
    host: ["HOST", "text"],
    port: ["PORT", "port"],
    url: ["URL", "text"],
    /** Address with a host name of its own, which keeps its cookies apart from those of another lease. */
    publicUrl: ["PUBLIC_URL", "text"],
} as const;

/** Process of an app that runs for a test. */
export type Endpoint = Reading<typeof endpointFields>;

export type Sender<Message = Payload> = Queue<Message> | QueueSender<Message> | Stream<Message>;

export type Receiver<Message = Payload> = Queue<Message> | QueueReceiver<Message>;

export type Subscriber<Message = Payload> = Stream<Message>;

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

export { read };
