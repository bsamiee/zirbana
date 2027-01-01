import { addAbortListener } from 'node:events';
import { setTimeout } from 'node:timers/promises';
import type { Payload, Stream } from '#connections';
import { decode, encode, untilAborted } from '#exchange';
import { assertIdle, type IdleClient, selected, type Transaction } from '#transaction';

// --- [VALUES] --------------------------------------------------------------------------

/** Longest time that a timer takes, in milliseconds. A longer one ends at once. */
const LONGEST_DELAY = 2 ** 31 - 1;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CLIENTS]

/** Client of Postgres.js, or a connected `Client` of `pg`, on the `url` of a stream. `poolUrl` has no session that could be told of new records. */
type SessionClient = Transaction & (
    | { listen(channel: string, notify: (payload: string) => void, start: () => void): PromiseLike<{ unlisten(): Promise<void> }> }
    | {
        on(event: 'notification', listener: (message: { readonly channel: string }) => void): unknown;
        on(event: 'error', listener: (error: Error) => void): unknown;
        on(event: 'end', listener: () => void): unknown;
        off(event: 'notification', listener: (message: { readonly channel: string }) => void): unknown;
        off(event: 'error', listener: (error: Error) => void): unknown;
        off(event: 'end', listener: () => void): unknown;
    }
);

// --- [ITEMS]

/** A record as its sender stored it. No schema is checked here, unlike before a handler of `subscribe`. */
interface StreamRecord<Message = Payload> {
    readonly kind: 'record';
    readonly cursor: string;
    readonly position: number | bigint;
    readonly id: string;
    readonly key: string | null;
    readonly sent: Date;
    readonly headers: Readonly<Record<string, string>>;
    readonly payload: Message;
}

/** Records behind the last cursor expired before they were read. `lost` counts their positions, and is `null` when the stream was made again or restored in place. */
interface Gap {
    readonly kind: 'gap';
    readonly cursor: string;
    readonly lost: number | bigint | null;
}

/** Nothing new since the cursor. The moment to show the other side of a connection that this one lives. */
interface Keepalive {
    readonly kind: 'keepalive';
    readonly cursor: string;
}

/** What a reader learns, each with the cursor behind which it goes on. A cursor is text that fits `Last-Event-ID`, a query and a cookie. */
type StreamItem<Message = Payload> = StreamRecord<Message> | Gap | Keepalive;

interface RecordOptions {
    /** Last cursor that the client has seen. A client without one, or with an empty one, begins at `from`. */
    readonly after?: string | undefined;
    /** Where a client without a cursor begins, at the `end` unless stated. */
    readonly from?: 'start' | 'end' | number | bigint | undefined;
    /** Milliseconds without an item before a `keepalive`, above zero, and 15,000 unless stated, as the HTML standard advises for server-sent events. */
    readonly keepalive?: number | undefined;
    /** Ends the reading without an error, as the stop of the program does. A server that closes waits for its open responses. */
    readonly signal?: AbortSignal | undefined;
}

type Page =
    | { readonly records: readonly (Omit<StreamRecord<never>, 'kind' | 'sent'> & { readonly sent: string })[] }
    | { readonly gap: { readonly lost: number | bigint | null; readonly resume: string } };

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [QUERIES]

const queries = new WeakMap<Transaction, Promise<unknown>>();

/** Ask a client, and one of `pg` one question after another, as it takes no second query from version 9 on. Postgres.js spreads them over its connections. */
const ask = (client: Transaction, text: string, parameters: (string | null)[]): Promise<unknown> => {
    const send = (): Promise<unknown> => selected(client, text, parameters);
    if ('unsafe' in client) return send();
    const answer = (queries.get(client) ?? Promise.resolve()).then(send, send);
    queries.set(client, answer);
    return answer;
};

// --- [SESSIONS]

/** Call `notify` at each notification of a channel, and after a break that Postgres.js repaired. `pg` repairs none, so its error ends the session. Returns how to stop, which leaves the channel open if another feed of the client uses it by then. */
const listen = async (client: SessionClient, channel: string, notify: () => void, session: AbortController): Promise<(isShared: boolean) => Promise<unknown>> => {
    if ('listen' in client) {
        const { unlisten } = await client.listen(channel, notify, notify);
        return unlisten;
    }
    const receive = (message: { readonly channel: string }): void => { if (message.channel === channel) notify(); };
    const fail = (error: Error): void => { session.abort(error); };
    const end = (): void => {
        leave();
        session.abort(new Error('The session that listens for new records ended'));
    };
    const leave = (): void => {
        client.off('notification', receive);
        client.off('error', fail);
        client.off('end', end);
    };
    client.on('notification', receive);
    client.on('error', fail);
    client.on('end', end);
    const stop = async (isShared: boolean): Promise<void> => {
        if (session.signal.aborted) return;
        leave();
        if (!isShared) await ask(client, `UNLISTEN "${channel}"`, []);
    };
    await ask(client, `LISTEN "${channel}"`, []).catch(async (error: unknown) => {
        await stop(true);
        throw error;
    });
    return stop;
};

const readPage = async (client: Transaction, stream: string, cursor: string): Promise<readonly (StreamRecord<never> | Gap)[]> => {
    const page = decode(String(await ask(client, 'SELECT jobs.records($1, $2)::text', [stream, cursor]))) as Page;
    return 'gap' in page
        ? [{ kind: 'gap', cursor: page.gap.resume, lost: page.gap.lost }]
        : page.records.map((record) => ({ ...record, kind: 'record' as const, sent: new Date(record.sent) }));
};

/** One session on a stream for all its readers. Those at the same cursor share the query for what follows it. */
const openFeed = async (client: SessionClient, stream: string, forget: () => void) => {
    const session = new AbortController();
    const reads = new Map<string, ReturnType<typeof readPage>>();
    let change = new AbortController();
    const wake = (): void => {
        reads.clear();
        change.abort();
        change = new AbortController();
    };
    addAbortListener(session.signal, () => {
        forget();
        wake();
    });
    assertIdle(client, 'Read a stream with a client of its own. One in a transaction hears of new records at its end');
    const channel = String(await ask(client, 'SELECT jobs.channel($1)', [stream]));
    const close = await listen(client, channel, wake, session);
    return {
        close,
        /** What follows a cursor, with a signal that aborts once there can be more and at the end of the session. */
        read: async (cursor: string) => {
            session.signal.throwIfAborted();
            const changed = change.signal;
            const reading = reads.getOrInsertComputed(cursor, () => readPage(client, stream, cursor));
            try {
                return { changed, page: await reading };
            } finally {
                if (reads.get(cursor) === reading) reads.delete(cursor);
            }
        },
    };
};

type Feed = Awaited<ReturnType<typeof openFeed>>;

const feeds = new WeakMap<SessionClient, Map<string, { readonly opening: Promise<Feed>; readers: number }>>();

/** Take part in the feed of a stream, which opens with its first reader and closes behind its last one. Leaving waits for no server. */
const joinFeed = (client: SessionClient, stream: string): Disposable & { readonly opening: Promise<Feed> } => {
    const open = feeds.getOrInsertComputed(client, () => new Map());
    const shared = open.getOrInsertComputed(stream, () => ({ opening: openFeed(client, stream, () => { forget(); }), readers: 0 }));
    const forget = (): void => { if (open.get(stream) === shared) open.delete(stream); };
    shared.readers += 1;
    shared.opening.catch(() => { forget(); });
    return {
        opening: shared.opening,
        [Symbol.dispose]: () => {
            shared.readers -= 1;
            if (shared.readers > 0) return;
            forget();
            shared.opening.then((feed) => feed.close(open.has(stream))).catch(() => {});
        },
    };
};

// --- [READING]

/** A place in a stream as text. Throws a `RangeError` for a number that is no exact position. */
const encodePosition = (from: 'start' | 'end' | number | bigint): string => (typeof from === 'string' ? from : encode(from));

/**
 * Cursor at a place of a stream, the `end` unless stated. A page that shows a state takes it before it reads that state, and hands both to the browser.
 *
 * @param client Client outside a transaction, as all readers of the stream would wait for the end of one.
 */
const streamCursor = async (client: IdleClient, { name }: Pick<Stream, 'name'>, from: 'start' | 'end' | number | bigint = 'end'): Promise<string> => {
    assertIdle(client, 'Take the cursor of a stream before the transaction, as its readers wait for the end of one that took it');
    return String(await ask(client, 'SELECT jobs.stream_cursor($1, $2)', [name, encodePosition(from)]));
};

/** Whether this time passes before the signal aborts. */
const passes = (milliseconds: number, signal: AbortSignal): Promise<boolean> =>
    setTimeout(Math.min(milliseconds, LONGEST_DELAY), true, { signal }).catch(() => false);

async function* follow<Message>(
    client: SessionClient, stream: Stream<Message>, { after, from }: RecordOptions, keepalive: number, stop: AbortSignal,
): AsyncGenerator<StreamItem<Message>, void, void> {
    try {
        stop.throwIfAborted();
        using session = joinFeed(client, stream.name);
        const feed = await untilAborted(stop, session.opening);
        let cursor = after === undefined || after === '' ? await untilAborted(stop, streamCursor(client, stream, from)) : after;
        let isQuiet = true;
        let quietUntil = 0;
        const reads = async function* () { while (!stop.aborted) yield untilAborted(stop, feed.read(cursor)); };
        for await (const { changed, page } of reads()) {
            for (const item of isQuiet && page.length === 0 ? [{ kind: 'keepalive', cursor } as const] : page) {
                yield item;
                stop.throwIfAborted();
                ({ cursor } = item);
                quietUntil = performance.now() + keepalive;
            }
            isQuiet = page.length === 0 && await passes(quietUntil - performance.now(), AbortSignal.any([stop, changed]));
        }
    } catch (error) {
        if (!stop.aborted) throw error;
    }
}

/**
 * Follow a stream without a consumer group, as a server does that pushes its records to browsers. Every reader gets every record, and nothing marks one as handled.
 *
 * The first item comes at once: a record, a gap, or a `keepalive` with the cursor of a client that has none yet. `return()` and `signal` end the iteration at once, also while it waits for a record or for the server. When the session is lost, the iteration fails with the error of the driver, and the client goes on with its last cursor.
 *
 * @param client Client on `url` of the stream. All readers of a program can share it, and share one session then.
 */
const records = <Message = Payload>(client: SessionClient, stream: Stream<Message>, { keepalive = 15_000, signal, ...place }: RecordOptions = {}): AsyncGenerator<StreamItem<Message>, void, void> => {
    if (!(keepalive > 0)) throw new RangeError(`A keepalive comes after a time above zero, not after ${keepalive} milliseconds`);
    const stopping = new AbortController();
    const items = follow(client, stream, place, keepalive, AbortSignal.any([stopping.signal, ...signal ? [signal] : []]));
    const end = items.return.bind(items);
    return Object.assign(items, {
        return: (value: void | PromiseLike<void>) => {
            stopping.abort();
            return end(value);
        },
    });
};

// --- [EXPORTS] -------------------------------------------------------------------------

export { encodePosition, type Gap, type Keepalive, type RecordOptions, records, type SessionClient, streamCursor, type StreamItem, type StreamRecord };
