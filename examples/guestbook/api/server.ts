import { once } from 'node:events';
import { createServer, type IncomingMessage } from 'node:http';
import { text } from 'node:stream/consumers';
import postgres from 'postgres';
import { queries } from './zirbana/queries.ts';
import { getDb } from './zirbana/resources.ts';

// --- [VALUES] --------------------------------------------------------------------------

const LONGEST_MESSAGE = 4_096;

await using sql = postgres(getDb().poolUrl);

// --- [OPERATIONS] ----------------------------------------------------------------------

const sign = async (request: IncomingMessage): Promise<readonly [status: number, body: unknown]> =>
    Number(request.headers['content-length']) <= LONGEST_MESSAGE
        ? [201, await sql`INSERT INTO entries (message) VALUES (${await text(request)}) RETURNING id, message`]
        : [413, { error: `State the length of the message, ${LONGEST_MESSAGE} bytes at most` }];

const answer = async (request: IncomingMessage): Promise<readonly [status: number, body: unknown]> => {
    const { pathname, searchParams } = new URL(`http://localhost${request.url}`);
    switch (`${request.method} ${pathname}`) {
        case 'GET /': return [200, await queries.db.search(sql, searchParams.get('q') ?? '')];
        case 'POST /': return sign(request);
        default: return [404, { error: 'No such endpoint' }];
    }
};

const unavailable = (error: unknown) => {
    console.error(error);
    return [500, { error: 'Guestbook unavailable' }] as const;
};

// --- [COMPOSITION] ---------------------------------------------------------------------

await using server = createServer((request, response) => {
    void answer(request).catch(unavailable).then(([status, body]) => {
        const connection = server.listening ? 'keep-alive' : 'close';
        response.writeHead(status, { connection, 'content-type': 'application/json' }).end(JSON.stringify(body));
    });
});

server.listen(Number(process.env.PORT), '0.0.0.0');
await once(process, 'SIGTERM');
