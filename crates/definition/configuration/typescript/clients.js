// --- [OPERATIONS] ----------------------------------------------------------------------

const http = {
    failures: new WeakMap(),

    // --- [JSON]

    finite: (value) => {
        if (typeof value === "number" && !Number.isFinite(value)) throw new RangeError(`A request cannot hold ${value}`);
        return value;
    },
    encode: (value) => JSON.stringify(value, (_, part) => typeof part === "bigint" ? JSON.rawJSON(String(part)) : http.finite(part)),
    decode: (text) => JSON.parse(text, (_, value, { source = "" }) => typeof value === "number" && !Number.isSafeInteger(value) && /^-?\d+$/.test(source) ? BigInt(source) : value),

    // --- [PARAMETERS]

    isStated: (value) => value !== undefined && value !== null,
    text: (value) => String(http.finite(value)),
    members: (value, encoding) => {
        if (value === undefined || value === null) return [];
        if (encoding === "json") return [[http.encode(value)]];
        if (Array.isArray(value)) return value.filter((item) => http.isStated(item)).map((item) => [http.text(item)]);
        if (typeof value === "object") return Object.entries(value).filter(([, part]) => http.isStated(part)).map(([name, part]) => [name, http.text(part)]);
        return [[http.text(value)]];
    },
    join: (members, encoding, escape) => members.map((member) => member.map((part) => escape(part)).join(encoding === "exploded" ? "=" : ",")).join(","),
    parameters: ({ parameters = {} }, input) => {
        const values = new Map(Object.entries(input));
        const stated = Object.entries(parameters).map(([argument, [location, name, encoding]]) => ({ argument, encoding, location, members: http.members(values.get(argument), encoding), name }));
        return Object.groupBy(stated.filter(({ location, members }) => location === "path" || members.length > 0), ({ location }) => location);
    },

    // --- [BODIES]

    parts: (value, fields) => {
        const described = new Map(Object.entries(fields));
        return Object.entries(value).flatMap(([name, stated]) => {
            const field = described.get(name);
            if (field === undefined) return [];
            const [kind, isRepeated, mediaType] = field;
            return Array.from(isRepeated ? stated ?? [] : [stated]).filter((item) => http.isStated(item)).map((item) => ({ item, kind, mediaType, name }));
        });
    },
    write: (item, kind) => kind === "json" ? http.encode(item) : http.text(item),
    quote: (text) => `"${text.replace(/[\r\n"]/g, (letter) => encodeURIComponent(letter))}"`,
    bodies: {
        bytes: (value) => [value],
        json: (value) => [http.encode(value)],
        text: (value) => [value],
        form: (value, fields) => [String(new URLSearchParams(http.parts(value, fields).map(({ item, kind, name }) => [name, http.write(item, kind)])))],
        multipart: (value, fields, boundary) => [
            ...http.parts(value, fields).flatMap(({ item, kind, mediaType, name }) => {
                const file = kind === "bytes" ? `; filename=${http.quote(item instanceof File ? item.name : "blob")}` : "";
                const type = (item instanceof Blob && item.type) || mediaType || { bytes: "application/octet-stream", json: "application/json", text: "" }[kind];
                const head = `--${boundary}\r\ncontent-disposition: form-data; name=${http.quote(name)}${file}\r\n${type && `content-type: ${type}\r\n`}\r\n`;
                return [head, kind === "bytes" ? item : http.write(item, kind), "\r\n"];
            }),
            `--${boundary}--\r\n`,
        ],
    },
    content: (value, [kind, mediaType, fields]) => {
        const boundary = crypto.randomUUID();
        return { data: new Blob(http.bodies[kind](value, fields ?? {}, boundary)), mediaType: kind === "multipart" ? `${mediaType}; boundary=${boundary}` : mediaType };
    },

    // --- [REQUESTS]

    path: (template, parameters) => {
        const path = parameters.reduce((text, { argument, encoding, members }) => text.replaceAll(`{${argument}}`, () => http.join(members, encoding, encodeURIComponent)), template);
        const segments = template.split("/");
        const isElsewhere = path.split("/").some((segment, index) => segment !== segments[index] && ["", ".", ".."].includes(segment));
        if (isElsewhere) throw new RangeError(`${template} with these arguments is another path, ${path}`);
        return path;
    },
    query: ({ encoding, members, name }) =>
        encoding === "exploded"
            ? members.map((member) => [name, ...member].slice(-2).map((part) => encodeURIComponent(part)).join("="))
            : [`${encodeURIComponent(name)}=${http.join(members, encoding, encodeURIComponent)}`],
    request: ({ call, input, options, url }) => {
        const { cookie = [], header = [], path = [], query = [] } = http.parameters(call, input);
        const search = query.flatMap((parameter) => http.query(parameter)).join("&");
        const cookies = cookie.map(({ encoding, members, name }) => `${name}=${http.join(members, encoding, encoding === "verbatim" ? String : encodeURIComponent)}`).join("; ");
        const content = call.body === undefined || input["body"] === undefined ? undefined : http.content(input["body"], call.body);
        const headers = new Headers();
        for (const [name, value] of Object.entries({ accept: call.accept, "content-type": content?.mediaType, cookie: cookies })) if (value) headers.set(name, value);
        for (const { encoding, members, name } of header) headers.set(name, http.join(members, encoding, String));
        for (const stated of options) new Headers(stated?.headers).forEach((value, name) => { headers.set(name, value); });
        return { data: content?.data, headers, method: call.method, url: `${url.replace(/\/$/, "")}${http.path(call.path, path)}${search && `?${search}`}` };
    },

    // --- [TRANSPORT]

    open: (url, options, data) =>
        new Promise((resolve, reject) => {
            const sending = request(url, options, resolve).on("error", reject);
            pipeline(data?.stream() ?? [], sending, (error) => { if (error) reject(error); });
        }),
    send: async ({ authority, signal }, { data, headers, method, url }) => {
        if (authority === undefined) return fetch(url, { body: data ?? null, headers, method, redirect: "manual", signal });
        const length = data === undefined ? {} : { "content-length": data.size };
        const answer = await http.open(url, { ca: authority, headers: { ...Object.fromEntries(headers), ...length }, method, signal }, data);
        const received = new Headers();
        for (const [name, values = []] of Object.entries(answer.headersDistinct)) for (const value of values) received.append(name, value);
        return { body: answer, headers: received, status: answer.statusCode ?? 0, statusText: answer.statusMessage ?? "" };
    },

    // --- [ANSWERS]

    essence: (mediaType) => (mediaType ?? "").replace(/;.*$/s, "").trim().toLowerCase(),
    isSuccess: (status) => status >= 200 && status < 300,
    stated: (answers, status) => answers[status] ?? (status < 600 ? answers[`${Math.trunc(status / 100)}XX`] ?? answers["default"] : undefined),
    find: (kinds, { headers, status }) => {
        const kind = http.stated(kinds, status);
        return kind === "json" && !/^$|[/+]json$/.test(http.essence(headers.get("content-type"))) ? undefined : kind;
    },
    read: async ({ body }, kind) => {
        const content = new Blob(await Array.fromAsync(body ?? []));
        if (kind === "none") return {};
        if (kind === "bytes") return { body: new Uint8Array(await content.arrayBuffer()) };
        const text = await content.text();
        return kind === "text" ? { body: text } : http.parse(text);
    },
    parse: (text) => {
        try {
            return { body: http.decode(text) };
        } catch (cause) {
            return { body: text === "" ? undefined : text, cause };
        }
    },
    fail: ({ call: { method, path }, calls, operation }, { headers, status, statusText }, { body, cause, isDescribed = false }) => {
        const title = `${operation} (${method} ${path}) answered ${status} ${statusText}`.trimEnd();
        const other = cause === undefined ? `${headers.get("content-type") ?? "no content type"}, which its description does not state` : "something else than the JSON that its description states";
        const failure = Object.assign(new Error(isDescribed ? title : `${title} with ${other}`, cause === undefined ? {} : { cause }), { operation, status, headers, body });
        http.failures.set(failure, isDescribed ? calls : undefined);
        return failure;
    },
    answer: async (exchange, received) => {
        const { failures = {}, results = {} } = exchange.call;
        const { status } = received;
        const kind = http.find(http.isSuccess(status) ? results : failures, received);
        const { body, cause } = await http.read(received, kind);
        const isDescribed = kind !== undefined && cause === undefined;
        if (isDescribed && http.isSuccess(status)) return Object.keys(results).length === 1 ? body : { status, body };
        throw http.fail(exchange, received, { body, cause: kind === undefined ? undefined : cause, isDescribed });
    },
    isFailure: (error) => error instanceof Error && http.failures.has(error),
    isDocumented: (calls) => (error) => error instanceof Error && http.failures.get(error) === calls,

    // --- [STREAMS]

    lines: async function* (body) {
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
    item: (exchange, received) => (text) => {
        const { body, cause } = http.parse(text);
        if (cause !== undefined) throw http.fail(exchange, received, { body, cause });
        return body;
    },
    documents: async function* (body, read) {
        for await (const line of http.lines(body)) if (line.trim() !== "") yield read(line);
    },
    field: (line) => {
        const [name = ""] = line.split(":", 1);
        return [name, line.slice(name.length + 1).replace(/^ /, "")];
    },
    events: async function* (body, kinds, read) {
        let id = "";
        let lines = [];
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
    event: (kinds, name, id, text, read) => {
        const isListed = typeof kinds === "string" || Object.hasOwn(kinds, name);
        const kind = typeof kinds === "string" ? kinds : kinds[isListed ? name : ""];
        const data = kind === "json" ? read(text) : text;
        return isListed ? { event: name, id, data } : { name, id, data };
    },

    // --- [CLIENTS]

    explain: ({ call, operation, signal, url }, error) => {
        signal.throwIfAborted();
        return http.isFailure(error) ? error : new Error(`${operation} (${call.method} ${url}${call.path}) failed`, { cause: error });
    },
    result: async (exchange) => {
        const sent = http.request(exchange);
        try {
            return await http.answer(exchange, await http.send(exchange, sent));
        } catch (error) {
            throw http.explain(exchange, error);
        }
    },
    items: async function* (exchange, stream) {
        const sent = http.request(exchange);
        try {
            const received = await http.send(exchange, sent);
            const read = http.item(exchange, received);
            const [mediaType, kinds] = (http.isSuccess(received.status) && http.stated(stream, received.status)) || [];
            const isStream = mediaType !== undefined && http.essence(received.headers.get("content-type")) === http.essence(mediaType);
            if (!isStream) await http.answer(exchange, received);
            else if (kinds === undefined) yield* http.documents(received.body, read);
            else yield* http.events(received.body, kinds, read);
        } catch (error) {
            throw http.explain(exchange, error);
        }
    },
    operation: (target, operation, call) => (...given) => {
        const [input, options] = call.body === undefined && call.parameters === undefined ? [{}, ...given] : given;
        const stated = [target.options, options];
        const signal = AbortSignal.any(stated.flatMap((option) => option?.signal ?? []));
        const exchange = { ...target, call, input: input ?? {}, operation, options: stated, signal };
        const { stream } = call;
        return stream === undefined ? http.result(exchange) : { [Symbol.asyncIterator]: () => http.items(exchange, stream) };
    },
    client: ({ authority, url }, calls, options) => {
        const trusted = authority !== null && url.startsWith("https:") ? readFileSync(authority) : undefined;
        return Object.fromEntries(Object.entries(calls).map(([operation, call]) => [operation, http.operation({ authority: trusted, calls, options, url }, operation, call)]));
    },
}
