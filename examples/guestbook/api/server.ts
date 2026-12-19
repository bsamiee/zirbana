import { createServer, type IncomingMessage } from 'node:http';
import { text } from 'node:stream/consumers';
import postgres from 'postgres';
import { resources } from './zirbana/resources.ts';

// --- [SERVICES] ------------------------------------------------------------------------

const sql = postgres(resources().db.poolUrl);

// --- [OPERATIONS] ----------------------------------------------------------------------

const entries = (search: string) => sql`
    SELECT id, message FROM entries
    WHERE message ILIKE ${`%${search}%`}
    ORDER BY id DESC LIMIT 50
`;

const sign = async (request: IncomingMessage) =>
    sql`INSERT INTO entries (message) VALUES (${await text(request)}) RETURNING id, message`;

// --- [COMPOSITION] ---------------------------------------------------------------------

const server = createServer(async (request, response) => {
    const { pathname, searchParams } = new URL(request.url ?? '/', 'http://localhost');
    const send = (status: number, body: unknown) => response.writeHead(status, { 'content-type': 'application/json' }).end(JSON.stringify(body));
    try {
        switch (`${request.method} ${pathname}`) {
            case 'GET /': return send(200, await entries(searchParams.get('q') ?? ''));
            case 'POST /': return send(201, await sign(request));
            default: return send(404, { error: 'No such endpoint' });
        }
    } catch (error) {
        console.error(error);
        return send(500, { error: 'Guestbook unavailable' });
    }
});

server.listen(Number(process.env.PORT), '0.0.0.0');
process.once('SIGTERM', () => server.close(() => void sql.end()));
