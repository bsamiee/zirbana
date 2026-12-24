import { createServer, type IncomingMessage } from 'node:http';
import { text } from 'node:stream/consumers';
import postgres from 'postgres';
import { getDb } from './zirbana/resources.ts';

// --- [VALUES] --------------------------------------------------------------------------

const sql = postgres(getDb().poolUrl);

// --- [OPERATIONS] ----------------------------------------------------------------------

const entries = (search: string) => sql`
    SELECT id, message FROM entries
    WHERE message ILIKE ${`%${search}%`}
    ORDER BY ${search ? sql`similarity(message, ${search}) DESC,` : sql``} id DESC LIMIT 50
`;

const sign = async (request: IncomingMessage) =>
    sql`INSERT INTO entries (message) VALUES (${await text(request)}) RETURNING id, message`;

const answer = async (request: IncomingMessage): Promise<readonly [status: number, body: unknown]> => {
    const { pathname, searchParams } = new URL(request.url ?? '/', 'http://localhost');
    switch (`${request.method} ${pathname}`) {
        case 'GET /': return [200, await entries(searchParams.get('q') ?? '')];
        case 'POST /': return [201, await sign(request)];
        default: return [404, { error: 'No such endpoint' }];
    }
};

const unavailable = (error: unknown) => {
    console.error(error);
    return [500, { error: 'Guestbook unavailable' }] as const;
};

// --- [COMPOSITION] ---------------------------------------------------------------------

const server = createServer((request, response) => {
    void answer(request).catch(unavailable).then(([status, body]) => response.writeHead(status, { 'content-type': 'application/json' }).end(JSON.stringify(body)));
});

server.listen(Number(process.env.PORT), '0.0.0.0');
process.once('SIGTERM', () => {
    server.close(() => {
        void sql.end();
    });
});
