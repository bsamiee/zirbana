import { app, backend, environment, ingress, instance, local, machine, node, place, postgres, queue, receive, route } from 'zirbana';
import { aws } from 'zirbana/aws';
import { azure } from 'zirbana/azure';
import { cloudflare } from 'zirbana/cloudflare';

const orders = postgres();
const invoices = queue('invoices', { database: orders });
const ledger = postgres({
    structure: './sql/ledger',
    extensions: ['btree_gin', { name: 'vector', version: '0.8.7' }],
    settings: { jit: false, statement_timeout: '2s', work_mem: 4096 },
});
const warehouse = postgres({ structure: './sql/warehouse' });
const billing = app('billing', node('./apps/billing'), {
    resources: { ledger, warehouse, invoices: receive(invoices, { database: ledger }), imports: queue({ database: warehouse }) },
    processes: { work: { entry: ['work.js'], port: 4000 } },
});
const shop = app('shop', node('./apps/shop', { env: { MODE: 'standard' } }), {
    resources: { db: orders, invoices, billing },
    settings: { region: 'eu', retries: 3, beta: false },
    processes: { web: { port: 3000 }, fill: { run: { seed: orders } } },
});
const letters = queue('letters');
const mail = app('mail', node('./apps/mail'), { resources: { letters: receive(letters) } });
const primary = machine('primary', aws.ec2({ instanceType: 'c8g.large', region: 'us-east-1', zone: 'us-east-1a' }));

const production = environment(
    'production',
    primary,
    instance('postgres', 'accounts', {
        serves: [billing, letters],
        hosted: azure.flexibleServer({ subscription: 'data-team', region: 'westus2', resourceGroup: 'accounts', tier: 'GeneralPurpose', size: 'Standard_D2s_v3' }),
    }),
    place(billing, { on: primary }),
    route(shop.processes.web),
    ingress(primary),
    { zone: cloudflare.zone('example.com'), apps: [billing, shop, mail] },
);

const development = local(instance('postgres', 'development', { serves: [billing, shop] }));
export default backend('studio', billing, shop, mail, production, development, {
    state: cloudflare.r2('studio-state'),
    hosted: [aws.objectStorage({ region: 'eu-west-1' })],
});
