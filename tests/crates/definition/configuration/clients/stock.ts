import assert from 'node:assert/strict';
import { once } from 'node:events';
import { createServer } from 'node:http2';
import { Code, ConnectError } from '@connectrpc/connect';
import { connectNodeAdapter } from '@connectrpc/connect-node';
import { stockClient } from './zirbana/clients/orders.ts';
import { Stock } from './zirbana/clients/orders/stock/v1/stock_pb.ts';

const handler = connectNodeAdapter({
    routes: (router) => {
        router.service(Stock, {
            get: ({ id }) => {
                if (id === 'none') throw new ConnectError('none', Code.NotFound);
                return { id, count: 9007199254740993n };
            },
            async *watch({ id }) {
                for (let count = 0n; ; count += 1n) yield await Promise.resolve({ id, count });
            },
        });
    },
});

await using server = createServer(handler).listen(0, 'localhost');
await once(server, 'listening');
const address = server.address();
assert(typeof address === 'object' && address !== null);

const stock = stockClient({ url: `http://localhost:${address.port}`, authority: null });
const count: bigint = (await stock.get({ id: 'pen' })).count;
assert.equal(count, 9007199254740993n);
for await (const item of stock.watch({ id: 'pen' })) if (item.count === 2n) break;
await assert.rejects(stock.get({ id: 'none' }), (error) => ConnectError.from(error).code === Code.NotFound);
// @ts-expect-error The service has no such field
const wrong = (): unknown => stock.get({ name: 'pen' });
// @ts-expect-error The connection has the address
const elsewhere = (): unknown => stockClient(undefined, { baseUrl: 'http://localhost' });
assert.deepEqual([typeof wrong, typeof elsewhere], ['function', 'function']);
process.exit();
