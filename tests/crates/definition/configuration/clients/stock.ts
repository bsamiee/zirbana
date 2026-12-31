import assert from 'node:assert/strict';
import { env } from 'node:process';
import { Code, ConnectError } from '@connectrpc/connect';
import { stockClient } from './zirbana/clients/stock.ts';

const url = env['STOCK_SECURE_URL'] ?? '';
for (const stock of [stockClient(), stockClient({ url, authority: env['AUTHORITY'] ?? '' })]) {
    const count: bigint = (await stock.get({ id: 'pen' })).count;
    assert.equal(count, 9007199254740993n);
    for await (const item of stock.watch({ id: 'pen' })) if (item.count === 2n) break;
    await assert.rejects(stock.get({ id: 'none' }), (error) => ConnectError.from(error).code === Code.NotFound);
    // @ts-expect-error The service has no such field
    const wrong = (): unknown => stock.get({ name: 'pen' });
    assert.equal(typeof wrong, 'function');
}
// @ts-expect-error The connection has the address
const elsewhere = (): unknown => stockClient(undefined, { baseUrl: url });
assert.equal(typeof elsewhere, 'function');
await assert.rejects(stockClient({ url, authority: null }).get({ id: 'pen' }), ConnectError);
