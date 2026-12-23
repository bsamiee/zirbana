import { app, backend, environment, machine, node, place, postgres, queue, receive, route, setting } from 'zirbana';
import { aws } from 'zirbana/aws';
import { azure } from 'zirbana/azure';
import { cloudflare } from 'zirbana/cloudflare';

const invoices = queue('invoices');
const ledger = postgres({
    structure: './sql/ledger',
    extensions: ['btree_gin', { name: 'vector', version: '0.8.7' }],
    settings: { jit: false, statement_timeout: '2s', work_mem: 4096 },
});
const warehouse = postgres({ structure: './sql/warehouse' });
const billing = app('billing', node('./apps/billing'), {
    needs: { ledger, warehouse, invoices: receive(invoices, { database: ledger }), imports: queue({ database: warehouse }) },
    processes: { work: { entry: ['work.js'] } },
});
const label = setting('standard');
const defaultLabel = setting('standard');
const shop = app('shop', node('./apps/shop', { env: { MODE: label, DEFAULT_MODE: defaultLabel } }), {
    needs: { db: postgres(), invoices },
    settings: { chosen: label, other: defaultLabel },
    processes: { web: { port: 3000 } },
});
const primary = machine('primary', aws.ec2({ instanceType: 'c8g.large', region: 'us-east-1', zone: 'us-east-1a' }));

export default backend('studio', {
    state: cloudflare.r2('studio-state'),
    hosted: [aws.objectStorage({ region: 'eu-west-1' })],
    apps: [billing, shop],
    environments: [environment('production', {
        zone: cloudflare.zone('example.com'),
        apps: [billing, shop],
        machines: [primary],
        place: [
            place(billing.processes.work, { on: primary }),
            place(postgres, { on: azure.flexibleServer({ subscription: 'data-team', region: 'westus2', tier: 'GeneralPurpose', size: 'Standard_D2s_v3' }) }),
        ],
        routes: [route(shop.processes.web)],
    })],
});
