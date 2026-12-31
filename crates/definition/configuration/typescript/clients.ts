import type { IncomingMessage } from "node:http";
import { request, type RequestOptions } from "node:https";
import { pipeline } from "node:stream";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CALLS]

type Content = "bytes" | "json" | "text";

type Encoding = "delimited" | "exploded" | "json" | "verbatim";

type Place = "cookie" | "header" | "path" | "query";

type Fields = readonly (readonly [name: string, kind: Content, isRepeated: boolean, mediaType: string | null])[];

type Answers = Readonly<Record<string, Content | "none">>;

type Events = readonly (readonly [name: string | null, kind: Content])[];

interface RequestBody {
    readonly kind: Content | "form" | "multipart";
    readonly mediaType: string;
    readonly fields: Fields;
}

interface Stream {
    readonly status: string;
    readonly mediaType: string;
    readonly events: Events | null;
}

interface Call {
    readonly method: string;
    readonly path: string;
    readonly parameters: readonly (readonly [argument: string, location: Place, name: string, encoding: Encoding])[];
    readonly body: RequestBody | null;
    readonly accept: string | null;
    readonly results: Answers;
    readonly failures: Answers;
    readonly stream: Stream | null;
}

/** Calls behind the operations of a client. Each states whether its answer is read whole or as a stream. */
export type Calls<Operations> = {
    readonly [Operation in keyof Operations]: Call & { readonly stream: Operations[Operation] extends (...input: never[]) => AsyncIterable<unknown> ? Stream : null };
};

// --- [EXCHANGES]

type Address = Pick<Process, "authority" | "url">;

type Input = Readonly<Record<string, any>>;

type Body = AsyncIterable<Uint8Array<ArrayBuffer>> | null;

type Members = readonly (readonly string[])[];

interface Parameter {
    readonly encoding: Encoding;
    readonly location: Place;
    readonly members: Members;
    readonly name: string;
}

interface Part {
    readonly item: any;
    readonly kind: Content;
    readonly mediaType: string | null;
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

// --- [OPERATIONS] ----------------------------------------------------------------------

const http = {
    failures: new WeakMap<Error, object | undefined>(),

    // --- [JSON]

    finite: (value: unknown): unknown => {
        if (typeof value === "number" && !Number.isFinite(value)) throw new RangeError(`A request cannot hold ${value}`);
        return value;
    },
    encode: (value: unknown): string => JSON.stringify(value, (_, part) => typeof part === "bigint" ? JSON.rawJSON(String(part)) : http.finite(part)),
    decode: (text: string): unknown => JSON.parse(text, (_, value, { source = "" }) => typeof value === "number" && !Number.isSafeInteger(value) && /^-?\d+$/.test(source) ? BigInt(source) : value),

    // --- [PARAMETERS]

    isStated: (value: unknown): boolean => value !== undefined && value !== null,
    text: (value: unknown): string => String(http.finite(value)),
    members: (value: unknown, encoding: Encoding): Members => {
        if (value === undefined || value === null) return [];
        if (encoding === "json") return [[http.encode(value)]];
        if (Array.isArray(value)) return value.filter((item) => http.isStated(item)).map((item) => [http.text(item)]);
        if (typeof value === "object") return Object.entries(value).filter(([, part]) => http.isStated(part)).map(([name, part]) => [name, http.text(part)]);
        return [[http.text(value)]];
    },
    join: (members: Members, encoding: Encoding, escape: (text: string) => string): string => members.map((member) => member.map((part) => escape(part)).join(encoding === "exploded" ? "=" : ",")).join(","),
    parameters: ({ parameters }: Call, input: Input): { readonly [Location in Place]?: readonly Parameter[] } => {
        const values = new Map(Object.entries(input));
        const stated = parameters.map(([argument, location, name, encoding]) => ({ encoding, location, members: http.members(values.get(argument), encoding), name }));
        return Object.groupBy(stated.filter(({ location, members }) => location === "path" || members.length > 0), ({ location }) => location);
    },

    // --- [BODIES]

    parts: (value: Input, fields: Fields): readonly Part[] =>
        Object.entries(value).flatMap(([name, stated]) => {
            const field = fields.find(([described]) => described === name);
            if (field === undefined) return [];
            const [, kind, isRepeated, mediaType] = field;
            return Array.from(isRepeated ? stated ?? [] : [stated]).filter((item) => http.isStated(item)).map((item) => ({ item, kind, mediaType, name }));
        }),
    write: (item: unknown, kind: Content): string => kind === "json" ? http.encode(item) : http.text(item),
    quote: (text: string): string => `"${text.replace(/[\r\n"]/g, (letter) => encodeURIComponent(letter))}"`,
    bodies: {
        bytes: (value: any): BlobPart[] => [value],
        json: (value: any): BlobPart[] => [http.encode(value)],
        text: (value: any): BlobPart[] => [value],
        form: (value: any, fields: Fields): BlobPart[] => [String(new URLSearchParams(http.parts(value, fields).map(({ item, kind, name }) => [name, http.write(item, kind)])))],
        multipart: (value: any, fields: Fields, boundary: string): BlobPart[] => [
            ...http.parts(value, fields).flatMap(({ item, kind, mediaType, name }) => {
                const file = kind === "bytes" ? `; filename=${http.quote(item instanceof File ? item.name : "blob")}` : "";
                const type = (item instanceof Blob && item.type) || mediaType || (kind === "bytes" ? "application/octet-stream" : "");
                const head = `--${boundary}\r\ncontent-disposition: form-data; name=${http.quote(name)}${file}\r\n${type && `content-type: ${type}\r\n`}\r\n`;
                return [head, kind === "bytes" ? item : http.write(item, kind), "\r\n"];
            }),
            `--${boundary}--\r\n`,
        ],
    },
    content: (value: unknown, { fields, kind, mediaType }: RequestBody): { readonly data: Blob; readonly mediaType: string } => {
        const boundary = crypto.randomUUID();
        return { data: new Blob(http.bodies[kind](value, fields, boundary)), mediaType: kind === "multipart" ? `${mediaType}; boundary=${boundary}` : mediaType };
    },

    // --- [REQUESTS]

    path: (template: string, parameters: readonly Parameter[]): string => {
        const path = parameters.reduce((text, { encoding, members, name }) => text.replaceAll(`{${name}}`, () => http.join(members, encoding, encodeURIComponent)), template);
        const segments = template.split("/");
        const isElsewhere = path.split("/").some((segment, index) => segment !== segments[index] && ["", ".", ".."].includes(segment));
        if (isElsewhere) throw new RangeError(`${template} with these arguments is another path, ${path}`);
        return path;
    },
    query: ({ encoding, members, name }: Parameter): readonly string[] =>
        encoding === "exploded"
            ? members.map((member) => [name, ...member].slice(-2).map((part) => encodeURIComponent(part)).join("="))
            : [`${encodeURIComponent(name)}=${http.join(members, encoding, encodeURIComponent)}`],
    request: ({ call, input, options, url }: Exchange): Sent => {
        const { cookie = [], header = [], path = [], query = [] } = http.parameters(call, input);
        const search = query.flatMap((parameter) => http.query(parameter)).join("&");
        const cookies = cookie.map(({ encoding, members, name }) => `${name}=${http.join(members, encoding, encoding === "verbatim" ? String : encodeURIComponent)}`).join("; ");
        const content = call.body === null || input["body"] === undefined ? undefined : http.content(input["body"], call.body);
        const headers = new Headers();
        for (const [name, value] of Object.entries({ accept: call.accept, "content-type": content?.mediaType, cookie: cookies })) if (value) headers.set(name, value);
        for (const { encoding, members, name } of header) headers.set(name, http.join(members, encoding, String));
        for (const stated of options) new Headers(stated?.headers).forEach((value, name) => { headers.set(name, value); });
        return { data: content?.data, headers, method: call.method, url: `${url.replace(/\/$/, "")}${http.path(call.path, path)}${search && `?${search}`}` };
    },

    // --- [TRANSPORT]

    open: (url: string, options: RequestOptions, data: Blob | undefined): Promise<IncomingMessage> =>
        new Promise((resolve, reject) => {
            const sending = request(url, options, resolve).on("error", reject);
            pipeline(data?.stream() ?? [], sending, (error) => { if (error) reject(error); });
        }),
    send: async ({ authority, signal }: Exchange, { data, headers, method, url }: Sent): Promise<Received> => {
        if (authority === undefined) return fetch(url, { body: data ?? null, headers, method, redirect: "manual", signal });
        const length = data === undefined ? {} : { "content-length": data.size };
        const answer = await http.open(url, { ca: authority, headers: { ...Object.fromEntries(headers), ...length }, method, signal }, data);
        const received = new Headers();
        for (const [name, values = []] of Object.entries(answer.headersDistinct)) for (const value of values) received.append(name, value);
        return { body: answer, headers: received, status: answer.statusCode ?? 0, statusText: answer.statusMessage ?? "" };
    },

    // --- [ANSWERS]

    essence: (mediaType: string | null): string => (mediaType ?? "").replace(/;.*$/s, "").trim().toLowerCase(),
    isSuccess: (status: number): boolean => status >= 200 && status < 300,
    stated: <Value>(answers: Readonly<Record<string, Value>>, status: number): Value | undefined => answers[status] ?? (status < 600 ? answers[`${Math.trunc(status / 100)}XX`] ?? answers["default"] : undefined),
    find: (kinds: Answers, { headers, status }: Received): Content | "none" | undefined => {
        const kind = http.stated(kinds, status);
        return kind === "json" && !/^$|[/+]json$/.test(http.essence(headers.get("content-type"))) ? undefined : kind;
    },
    read: async ({ body }: Received, kind: Content | "none" | undefined): Promise<Read> => {
        const content = new Blob(await Array.fromAsync(body ?? []));
        if (kind === "none") return {};
        if (kind === "bytes") return { body: new Uint8Array(await content.arrayBuffer()) };
        const text = await content.text();
        return kind === "text" ? { body: text } : http.parse(text);
    },
    parse: (text: string): Read => {
        try {
            return { body: http.decode(text) };
        } catch (cause) {
            return { body: text === "" ? undefined : text, cause };
        }
    },
    fail: ({ call: { method, path }, calls, operation }: Exchange, { headers, status, statusText }: Received, { body, cause, isDescribed = false }: Read & { readonly isDescribed?: boolean }): Error => {
        const title = `${operation} (${method} ${path}) answered ${status} ${statusText}`.trimEnd();
        const other = cause === undefined ? `${headers.get("content-type") ?? "no content type"}, which its description does not state` : "something else than the JSON that its description states";
        const failure = Object.assign(new Error(isDescribed ? title : `${title} with ${other}`, cause === undefined ? {} : { cause }), { operation, status, headers, body });
        http.failures.set(failure, isDescribed ? calls : undefined);
        return failure;
    },
    answer: async (exchange: Exchange, received: Received): Promise<unknown> => {
        const { failures, results } = exchange.call;
        const { status } = received;
        const kind = http.find(http.isSuccess(status) ? results : failures, received);
        const { body, cause } = await http.read(received, kind);
        const isDescribed = kind !== undefined && cause === undefined;
        if (isDescribed && http.isSuccess(status)) return Object.keys(results).length === 1 ? body : { status, body };
        throw http.fail(exchange, received, { body, cause: kind === undefined ? undefined : cause, isDescribed });
    },
    isFailure: (error: unknown): boolean => error instanceof Error && http.failures.has(error),
    isDocumented: (calls: object) => (error: unknown): boolean => error instanceof Error && http.failures.get(error) === calls,

    // --- [STREAMS]

    lines: async function* (body: Body): AsyncGenerator<string> {
        const decoder = new TextDecoder();
        let rest = "";
        let isAfterReturn = false;
        for await (const chunk of body ?? []) {
            const text = decoder.decode(chunk, { stream: true });
            const [first = "", ...lines] = (isAfterReturn ? text.replace(/^\n/, "") : text).split(/\r\n|\n|\r/);
            rest += first;
            for (const line of lines) {
                yield rest;
                rest = line;
            }
            isAfterReturn = text === "" ? isAfterReturn : text.endsWith("\r");
        }
        rest += decoder.decode();
        if (rest !== "") yield rest;
    },
    item: (exchange: Exchange, received: Received) => (text: string): unknown => {
        const { body, cause } = http.parse(text);
        if (cause !== undefined) throw http.fail(exchange, received, { body, cause });
        return body;
    },
    documents: async function* (body: Body, read: (text: string) => unknown): AsyncGenerator<unknown> {
        for await (const line of http.lines(body)) if (line.trim() !== "") yield read(line);
    },
    field: (line: string): readonly [name: string, value: string] => {
        const [name = ""] = line.split(":", 1);
        return [name, line.slice(name.length + 1).replace(/^ /, "")];
    },
    events: async function* (body: Body, kinds: Events, read: (text: string) => unknown): AsyncGenerator<unknown> {
        let id = "";
        let lines: string[] = [];
        for await (const line of http.lines(body)) {
            if (line !== "") {
                lines.push(line);
                continue;
            }
            const { data = [], event = [], id: ids = [] } = Object.groupBy(lines.map((stated) => http.field(stated)), ([name]) => name);
            id = ids.at(-1)?.[1] ?? id;
            lines = [];
            if (data.length > 0) yield http.event(kinds, event.at(-1)?.[1] || "message", id, data.map(([, value]) => value).join("\n"), read);
        }
    },
    event: (kinds: Events, name: string, id: string, text: string, read: (text: string) => unknown): unknown => {
        const listed = kinds.find(([stated]) => stated === name);
        const kind = (listed ?? kinds.find(([stated]) => stated === null))?.[1];
        const data = kind === "json" ? read(text) : text;
        return listed !== undefined || kinds.every(([stated]) => stated === null) ? { event: name, id, data } : { name, id, data };
    },

    // --- [CLIENTS]

    explain: ({ call, operation, signal, url }: Exchange, error: unknown): unknown => {
        signal.throwIfAborted();
        return http.isFailure(error) ? error : new Error(`${operation} (${call.method} ${url}${call.path}) failed`, { cause: error });
    },
    result: async (exchange: Exchange): Promise<unknown> => {
        const sent = http.request(exchange);
        try {
            return await http.answer(exchange, await http.send(exchange, sent));
        } catch (error) {
            throw http.explain(exchange, error);
        }
    },
    items: async function* (exchange: Exchange, stream: Stream): AsyncGenerator<unknown> {
        const sent = http.request(exchange);
        try {
            const received = await http.send(exchange, sent);
            const read = http.item(exchange, received);
            const isStated = http.isSuccess(received.status) && http.stated({ [stream.status]: true }, received.status);
            if (!isStated || http.essence(received.headers.get("content-type")) !== http.essence(stream.mediaType)) await http.answer(exchange, received);
            else if (stream.events === null) yield* http.documents(received.body, read);
            else yield* http.events(received.body, stream.events, read);
        } catch (error) {
            throw http.explain(exchange, error);
        }
    },
    operation: (target: Target, operation: string, call: Call) => (...given: any[]): unknown => {
        const [input, options] = call.body === null && call.parameters.length === 0 ? [{}, ...given] : given;
        const stated = [target.options, options];
        const signal = AbortSignal.any(stated.flatMap((option) => option?.signal ?? []));
        const exchange = { ...target, call, input: input ?? {}, operation, options: stated, signal };
        const { stream } = call;
        return stream === null ? http.result(exchange) : { [Symbol.asyncIterator]: () => http.items(exchange, stream) };
    },
    client: ({ authority, url }: Address, calls: Readonly<Record<string, Call>>, options?: CallOptions): any => {
        const trusted = authority !== null && url.startsWith("https:") ? readFileSync(authority) : undefined;
        return Object.fromEntries(Object.entries(calls).map(([operation, call]) => [operation, http.operation({ authority: trusted, calls, options, url }, operation, call)]));
    },
};

/** Operations of a process by the table of its calls. */
export const createOperations = http.client as <Operations>(connection: Address, calls: Calls<Operations>, options?: CallOptions) => Operations;

/** Whether an error is an answer of a called process, documented or not. */
export const isFailure = http.isFailure as (error: unknown) => error is Failure;

/** Tells the documented failures of a client from every other error. */
export const isDocumented = http.isDocumented as <Documented extends Failure>(calls: object) => (error: unknown) => error is Documented;
