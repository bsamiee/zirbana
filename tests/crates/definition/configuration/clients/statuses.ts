import assert from 'node:assert/strict';
import { once } from 'node:events';
import { createServer } from 'node:http';
import { isFailure } from './zirbana/clients.ts';
import { isOrdersFailure, type OrdersClient, ordersClient } from './zirbana/clients/orders.ts';

// --- [OPERATIONS] ----------------------------------------------------------------------

const bodies = new Map([['201', '{"id":"a"}'], ['202', '{"receipt":"b"}'], ['409', '{"holder":"c"}'], ['500', '{"until":"d"}'], ['404', '{"title":"e"}']]);

const changes = ['event: change\ndata: {"added":1}', 'event: change\ndata: {"removed":2}', 'event: later\ndata: 3', 'data: 4'];

const place = async (orders: OrdersClient, status: number): Promise<string> => {
    try {
        const answer = await orders.placeOrder({ status, x1: 'one', x12: 'two' });
        if (answer.status === 201) return answer.body.id;
        return answer.body.receipt;
    } catch (error) {
        if (!isOrdersFailure(error) || error.operation !== 'placeOrder') throw error;
        if (error.status === 409) return error.body.holder;
        if (error.status === 503) {
            const closed: undefined = error.body;
            return String(closed);
        }
        if (error.status === 500) return error.body.until;
        return 'title' in error.body ? error.body.title : error.body.until;
    }
};

// --- [TESTS] ---------------------------------------------------------------------------

await using server = createServer(({ url = '' }, response) => {
    const { pathname, search } = new URL(url, 'http://localhost');
    const status = pathname.slice('/orders/'.length);
    if (pathname === '/changes') response.writeHead(200, { 'content-type': 'text/event-stream' }).end(changes.map((change) => `${change}\n\n`).join(''));
    else if (search === '?x1=one&x_1=two') response.writeHead(Number(status), { 'content-type': 'application/json' }).end(bodies.get(status));
    else response.writeHead(400).end();
}).listen(0, 'localhost');
await once(server, 'listening');
const address = server.address();
assert(typeof address === 'object' && address !== null);
const orders = ordersClient({ url: `http://localhost:${address.port}`, authority: null });

assert.deepEqual(await Promise.all([201, 202, 409, 500, 503, 404].map((status) => place(orders, status))), ['a', 'b', 'c', 'd', 'undefined', 'e']);
await assert.rejects(place(orders, 502), (error) => isFailure(error) && error.status === 502 && error.cause instanceof SyntaxError);

const events: (bigint | number)[] = [];
for await (const change of orders.watchChanges()) {
    if (change.event === undefined) events.push(change.data, change.name.length);
    else events.push('added' in change.data ? change.data.added : change.data.removed);
}
assert.deepEqual(events, [1, 2, 3, 5, 4, 7]);
