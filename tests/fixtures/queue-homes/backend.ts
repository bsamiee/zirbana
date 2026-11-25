import { app, backend, node, postgres, queue, receive } from 'zirbana';

const invoices = queue('invoices');
const ledger = postgres({ structure: './sql/ledger' });
const warehouse = postgres({ structure: './sql/warehouse' });

export default backend('studio', {
    apps: [
        app('billing', node('./apps/billing'), { needs: { ledger, warehouse, invoices: receive(invoices, { database: ledger }), imports: queue({ database: warehouse }) } }),
        app('shop', node('./apps/shop'), { needs: { db: postgres(), invoices } }),
    ],
});
