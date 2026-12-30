// --- [TYPES] ---------------------------------------------------------------------------

// --- [CALLS]

type Content = "bytes" | "json" | "text";

type Encoding = "delimited" | "exploded" | "json" | "verbatim";

type Place = "cookie" | "header" | "path" | "query";

type Fields = Readonly<Record<string, readonly [content: Content, isRepeated: boolean, mediaType?: string]>>;

type Answers = Readonly<Record<string, Content | "none">>;

type Events = "json" | "text" | Readonly<Record<string, "json" | "text">>;

type Streams = Readonly<Record<string, readonly [mediaType: string, events?: Events]>>;

interface Call {
    readonly method: string;
    readonly path: string;
    readonly parameters?: Readonly<Record<string, readonly [location: Place, name: string, encoding: Encoding]>>;
    readonly body?: readonly [content: Content | "form" | "multipart", mediaType: string, fields?: Fields];
    readonly accept?: string;
    readonly results?: Answers;
    readonly failures?: Answers;
    readonly stream?: Streams;
}

/** Calls behind the operations of a client. Each states whether its answer is read whole or as a stream. */
export type Calls<Operations> = {
    readonly [Operation in keyof Operations]: Call & Required<Pick<Call, Operations[Operation] extends (...input: never[]) => AsyncIterable<unknown> ? "stream" : "results">>;
};

// --- [EXCHANGES]

type Address = Pick<Process, "authority" | "url">;

type Input = Readonly<Record<string, any>>;

type Body = AsyncIterable<Uint8Array<ArrayBuffer>> | null;

type Members = readonly (readonly string[])[];

interface Parameter {
    readonly argument: string;
    readonly encoding: Encoding;
    readonly location: Place;
    readonly members: Members;
    readonly name: string;
}

interface Part {
    readonly item: any;
    readonly kind: Content;
    readonly mediaType: string | undefined;
    readonly name: string;
}

interface Target {
    readonly authority: RequestOptions["ca"];
    readonly calls: object;
    readonly options: CallOptions | undefined;
    readonly url: string;
}

interface Exchange extends Omit<Target, "options"> {
    readonly call: Call;
    readonly input: Input;
    readonly operation: string;
    readonly options: readonly (CallOptions | undefined)[];
    readonly signal: AbortSignal;
}

interface Sent {
    readonly data: Blob | undefined;
    readonly headers: Headers;
    readonly method: string;
    readonly url: string;
}

interface Read {
    readonly body?: unknown;
    readonly cause?: unknown;
}

interface Received {
    readonly body: Body;
    readonly headers: Headers;
    readonly status: number;
    readonly statusText: string;
}

interface Http {
    readonly failures: WeakMap<Error, object | undefined>;

    // --- [JSON]

    readonly finite: (value: unknown) => unknown;
    readonly encode: (value: unknown) => string;
    readonly decode: (text: string) => unknown;

    // --- [PARAMETERS]

    readonly isStated: (value: unknown) => boolean;
    readonly text: (value: unknown) => string;
    readonly members: (value: unknown, encoding: Encoding) => Members;
    readonly join: (members: Members, encoding: Encoding, escape: (text: string) => string) => string;
    readonly parameters: (call: Call, input: Input) => { readonly [Location in Place]?: readonly Parameter[] };

    // --- [BODIES]

    readonly parts: (value: Input, fields: Fields) => readonly Part[];
    readonly write: (item: unknown, kind: Content) => string;
    readonly quote: (text: string) => string;
    readonly bodies: Readonly<Record<Content | "form" | "multipart", (value: any, fields: Fields, boundary: string) => BlobPart[]>>;
    readonly content: (value: unknown, body: Required<Call>["body"]) => { readonly data: Blob; readonly mediaType: string };

    // --- [REQUESTS]

    readonly path: (template: string, parameters: readonly Parameter[]) => string;
    readonly query: (parameter: Parameter) => readonly string[];
    readonly request: (exchange: Exchange) => Sent;

    // --- [TRANSPORT]

    readonly open: (url: string, options: RequestOptions, data: Blob | undefined) => Promise<IncomingMessage>;
    readonly send: (exchange: Exchange, sent: Sent) => Promise<Received>;

    // --- [ANSWERS]

    readonly essence: (mediaType: string | null) => string;
    readonly isSuccess: (status: number) => boolean;
    readonly stated: <Value>(answers: Readonly<Record<string, Value>>, status: number) => Value | undefined;
    readonly find: (kinds: Answers, received: Received) => Content | "none" | undefined;
    readonly read: (received: Received, kind: Content | "none" | undefined) => Promise<Read>;
    readonly parse: (text: string) => Read;
    readonly fail: (exchange: Exchange, received: Received, answer: Read & { readonly isDescribed?: boolean }) => Error;
    readonly answer: (exchange: Exchange, received: Received) => Promise<unknown>;
    readonly isFailure: (error: unknown) => boolean;
    readonly isDocumented: (calls: object) => (error: unknown) => boolean;

    // --- [STREAMS]

    readonly lines: (body: Body) => AsyncIterable<string>;
    readonly item: (exchange: Exchange, received: Received) => (text: string) => unknown;
    readonly documents: (body: Body, read: (text: string) => unknown) => AsyncIterable<unknown>;
    readonly field: (line: string) => readonly [name: string, value: string];
    readonly events: (body: Body, kinds: Events, read: (text: string) => unknown) => AsyncIterable<unknown>;
    readonly event: (kinds: Events, name: string, id: string, text: string, read: (text: string) => unknown) => unknown;

    // --- [CLIENTS]

    readonly explain: (exchange: Exchange, error: unknown) => unknown;
    readonly result: (exchange: Exchange) => Promise<unknown>;
    readonly items: (exchange: Exchange, stream: Required<Call>["stream"]) => AsyncIterator<unknown>;
    readonly operation: (target: Target, operation: string, call: Call) => (...given: any[]) => unknown;
    readonly client: (connection: Address, calls: Readonly<Record<string, Call>>, options?: CallOptions) => any;
}
