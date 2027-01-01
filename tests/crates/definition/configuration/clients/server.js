import { once } from 'node:events';
import { readFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { createServer as createSecureServer } from 'node:https';
import { argv } from 'node:process';
import { setTimeout } from 'node:timers/promises';

// --- [OPERATIONS] ----------------------------------------------------------------------

const answer = (response, status, type, text) => {
    response.writeHead(status, { 'content-type': type });
    response.end(text);
};

const readOrder = ({ headers, method, url }, response, id) => {
    const note = JSON.stringify([method, url, headers['x-trace'], headers['cookie'], headers['authorization']].filter((part) => part !== undefined).join(' '));
    const answers = {
        0: () => answer(response, 404, 'application/problem+json', '{"title":"none"}'),
        1: () => answer(response, 404, 'text/plain', '404 page not found'),
        2: () => response.writeHead(200, { 'content-type': 'application/json' }).write('{"id":'),
        3: () => answer(response, 200, 'application/json', '{"id":3,"state":"refunded","added":true}'),
        5: () => answer(response, 200, 'application/json', ''),
        6: () => answer(response, 203, 'application/json', '{"id":6,"state":"open"}'),
        8: () => answer(response, 200, 'text/html', '{"id":8,"state":"open"}'),
        9: () => response.writeHead(200).end('{"id":9,"state":"open"}'),
    };
    (answers[id] ?? (() => answer(response, 200, 'application/json', `{"id":${id},"state":"open","note":${note}}`)))();
};

const echo = ({ headers }, response, _, body) => answer(response, 200, 'text/plain', `${headers['content-type']} ${body}`);

const events = [
    ': comment\r\nevent: changed\r\ndata: {"id":9007199254740993,\r\ndata: "state":"open","note":"é"}\r\nid: 7\r',
    '\n\r\nevent: added\ndata: unknown\n\nevent: closed\ndata: bye\n\nevent: closed\ndata: incomplete\n',
];

const routes = [
    ['POST', /^\/orders$/, (request, response, _, body) => {
        const isQueued = body.includes('"total":1}');
        answer(response, isQueued ? 202 : 201, 'application/json', isQueued ? '{"job":"j1"}' : body.replace('{', '{"id":7,'));
    }],
    ['GET', /^\/orders\/(\d+)/, readOrder],
    ['DELETE', /^\/orders\/0$/, (request, response) => answer(response, 409, 'application/problem+json', '{"title":"shipped"}')],
    ['DELETE', /^\/orders\/\d+$/, (request, response) => response.writeHead(204, { 'set-cookie': 'session=ann; Path=/' }).end()],
    ['POST', /^\/orders\/([^/]+)\/photos$/, (request, response, id, body) => {
        const parts = body.matchAll(/name="(\w+)"(?:; filename="([^"]+)")?(?:\r\ncontent-type: ([^\r]+))?\r\n(?:content-length: \d+\r\n)?\r\n([^\r]*)/gi);
        answer(response, 200, 'text/plain', [id, ...parts.map(([, name, file, type, text]) => [name, file, type, text].filter((part) => part !== undefined).join(':'))].join('\n'));
    }],
    ['PUT', /^\/orders\/\d+\/(?:note|label)$/, echo],
    ['PATCH', /^\/orders\/\d+\/note$/, echo],
    ['GET', /^\/events$/, async (request, response) => {
        response.writeHead(Number(request.headers['x-status'] ?? 200), { 'content-type': request.headers['x-type'] ?? 'text/event-stream; charset=utf-8' });
        for (const part of events) {
            response.write(part);
            await setTimeout(20);
        }
        if (request.headers['x-endless'] === undefined) response.end();
        else while (!response.destroyed) await setTimeout(5, response.write('event: closed\ndata: again\n\n'));
    }],
    ['GET', /^\/lines(\?cut=true)?$/, async (request, response, isCut) => {
        response.writeHead(Number(request.headers['x-status'] ?? 200), { 'content-type': request.headers['x-type'] ?? 'application/jsonl' });
        response.write('{"id":1,"state":"open"}\n{"id":90071992');
        await setTimeout(20);
        if (isCut === undefined) response.end(`54740993,"state":"paid"}\n\n{"id":3,"state":"open"${request.headers['x-broken'] === undefined ? '}' : ''}`);
        else response.destroy();
    }],
];

const handle = async (request, response) => {
    const body = Buffer.concat(await Array.fromAsync(request)).toString('latin1');
    const route = routes.find(([method, path]) => method === request.method && path.test(request.url));
    if (route === undefined) return answer(response, 404, 'text/plain', '404 page not found');
    const [, path, run] = route;
    return run(request, response, path.exec(request.url)[1], body);
};

// --- [ENTRY_POINTS] --------------------------------------------------------------------

const [, , cert, key] = argv;
const servers = [createServer(handle), createSecureServer({ cert: readFileSync(cert), key: readFileSync(key) }, handle)];
const ports = await Promise.all(servers.map(async (server) => {
    await once(server.listen(0, 'localhost'), 'listening');
    return server.address().port;
}));
console.log(JSON.stringify(ports));
