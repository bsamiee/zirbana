import assert from 'node:assert/strict';
import { env } from 'node:process';
import { isFailure } from './zirbana/clients.ts';
import { type Order, type OrderInput, isOrdersFailure, ordersClient } from './zirbana/clients/orders.ts';

// --- [OPERATIONS] ----------------------------------------------------------------------

const failed = (call: Promise<unknown>): Promise<unknown> => call.then(() => assert.fail('the call succeeded'), (error: unknown) => error);

const collected = async <Item>(items: AsyncIterable<Item>, taken: Item[] = []): Promise<unknown> => {
    try {
        for await (const item of items) taken.push(item);
    } catch (error) {
        return error;
    }
    return undefined;
};

// --- [TESTS] ---------------------------------------------------------------------------

const leased = { host: 'localhost', url: env['ORDERS_SECURE_URL'] ?? '', authority: env['AUTHORITY'] ?? '', publicUrl: '' };

for (const orders of [ordersClient(), ordersClient(leased, { headers: { authorization: 'Bearer amber' } })]) {
    const signature = await orders.getOrder({ id: 7 });
    const isLeased = signature.note?.includes('Bearer amber') ?? false;

    // --- [CALLS]

    const order: Order = await orders.getOrder({ id: 9007199254740993n, tag: ['a b', 'c&d'], xTrace: 7, session: 'a;b' });
    const note = `GET /orders/9007199254740993?tag=a%20b&tag=c%26d 7 session=a%3Bb${isLeased ? ' Bearer amber' : ''}`;
    assert.deepEqual(order, { id: 9007199254740993n, state: 'open', note });
    assert.deepEqual(await orders.getOrder({ id: 3 }), { id: 3, state: 'refunded', added: true });

    const paid: OrderInput = { state: 'paid', total: 9007199254740993n };
    const created = await orders.createOrder({ body: paid });
    const total: number | bigint | undefined = created.status === 201 ? created.body.total : undefined;
    assert.equal(total, 9007199254740993n);
    const queued = await orders.createOrder({ body: { state: 'paid', total: 1 } });
    const job: string | undefined = queued.status === 202 ? queued.body.job : undefined;
    assert.equal(job, 'j1');
    assert.equal(await orders.cancelOrder({ id: 7 }), undefined);

    const files = [new File(['one'], 'one.png', { type: 'image/png' }), new TextEncoder().encode('two')];
    const arrived: string = await orders.addPhotos({ id: 'a/b', files, caption: 'Désert', size: { width: 3 } });
    assert.deepEqual(arrived.split('\n'), ['a%2Fb', 'caption:DÃ©sert', 'files:one.png:image/png:one', 'files:blob:image/png:two', 'size:application/json:{"width":3}']);
    assert.equal(await orders.writeNote({ id: 7, body: 'Désert' }), 'text/plain; charset=utf-8 DÃ©sert');
    assert.equal(await orders.changeNote({ id: 7, body: null }), 'application/json null');
    assert.equal(await orders.labelOrder({ body: 7, body2: { text: 'fragile' } }), 'application/json {"text":"fragile"}');
    for (const id of ['', '..']) await assert.rejects(orders.addPhotos({ id, files: [] }), RangeError);

    // --- [FAILURES]

    const missing = await failed(orders.getOrder({ id: 0 }));
    assert(isOrdersFailure(missing) && missing.operation === 'getOrder');
    const status: 404 = missing.status;
    const title: string = missing.body.title;
    assert.deepEqual([status, title, missing.message], [404, 'none', 'getOrder (GET /orders/{id}) answered 404 Not Found']);
    const refused = await failed(orders.cancelOrder({ id: 0 }));
    assert(isOrdersFailure(refused) && refused.operation === 'cancelOrder');
    assert.deepEqual([refused.status, refused.body], [409, { title: 'shipped' }]);
    const foreign = await failed(orders.getOrder({ id: 1 }));
    assert(isFailure(foreign) && !isOrdersFailure(foreign));
    assert.deepEqual([foreign.status, foreign.headers.get('content-type'), foreign.body], [404, 'text/plain', '404 page not found']);
    for (const [id, status, body] of [[5, 200, undefined], [6, 203, { id: 6, state: 'open' }], [8, 200, { id: 8, state: 'open' }]] as const) {
        const undocumented = await failed(orders.getOrder({ id }));
        assert(isFailure(undocumented) && !isOrdersFailure(undocumented), `order ${id}`);
        assert.deepEqual([undocumented.status, undocumented.body], [status, body]);
    }
    assert.deepEqual(await orders.getOrder({ id: 9 }), { id: 9, state: 'open' });

    // --- [CANCELLATION]

    const reason = new Error('enough');
    assert.equal(await failed(orders.getOrder({ id: 2 }, { signal: AbortSignal.abort(reason) })), reason);
    const stopping = new AbortController();
    setTimeout(() => { stopping.abort(reason); }, 50);
    assert.equal(await failed(orders.getOrder({ id: 2 }, { signal: stopping.signal })), reason);
    assert.equal(await collected(orders.watchOrders({ headers: { 'x-endless': 'yes' }, signal: AbortSignal.any([stopping.signal]) })), reason);

    // --- [STREAMS]

    const changes = orders.watchOrders();
    const changed = { event: 'changed', id: '7', data: { id: 9007199254740993n, state: 'open', note: 'é' } };
    for (const events of [await Array.fromAsync(changes), await Array.fromAsync(changes)]) {
        assert.deepEqual(events, [changed, { name: 'added', id: '7', data: 'unknown' }, { event: 'closed', id: '7', data: 'bye' }]);
    }
    for await (const change of orders.watchOrders({ headers: new Headers({ 'x-endless': 'yes' }) })) {
        const text: string = change.event === 'changed' ? change.data.state : change.data;
        const other: string | undefined = change.event === undefined ? change.name : undefined;
        assert.equal(other, text === 'unknown' ? 'added' : undefined);
        if (text === 'again') break;
    }
    assert.deepEqual((await Array.fromAsync(orders.exportOrders())).map(({ id }) => id), [1, 9007199254740993n, 3]);
    const whole: Order[] = [];
    const cut = await collected(orders.exportOrders({ cut: true }), whole);
    assert(cut instanceof Error && !isFailure(cut));
    assert.deepEqual([whole.length, cut.message.startsWith('exportOrders (GET ')], [1, true]);
    for (const [status, type] of [[200, 'text/plain'], [203, 'application/jsonl'], [203, 'text/event-stream']] as const) {
        const other = { headers: { 'x-status': String(status), 'x-type': type } };
        for (const refused of [await collected(orders.watchOrders(other)), await collected(orders.exportOrders({}, other))]) {
            assert(isFailure(refused) && !isOrdersFailure(refused));
            assert.deepEqual([refused.status, refused.headers.get('content-type')], [status, type]);
        }
    }
    const broken = await collected(orders.exportOrders({}, { headers: { 'x-broken': 'yes' } }));
    assert(isFailure(broken) && !isOrdersFailure(broken));
    assert.deepEqual([broken.status, broken.body], [200, '{"id":3,"state":"open"']);

    // --- [REFUSALS]

    const refusals = (): unknown => [
        // @ts-expect-error The description knows no such state
        orders.createOrder({ body: { state: 'lost' } }),
        // @ts-expect-error The server alone states the ID
        orders.createOrder({ body: { id: 1, state: 'open' } }),
        // @ts-expect-error An order is read by its ID
        orders.getOrder(),
        // @ts-expect-error No client can write its parameter
        orders.findOrders,
        // @ts-expect-error The 404 of `getOrder` has a title alone
        missing.body.detail,
    ];
    assert.equal(typeof refusals, 'function');
}

await assert.rejects(ordersClient({ url: leased.url, authority: null }).cancelOrder({ id: 7 }), ({ cause }: Error) => cause !== undefined);
