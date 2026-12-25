import { app, type App, instance, machine, node, postgres, queue, receive } from 'zirbana';
import { aws } from 'zirbana/aws';

const main = postgres();

const archive = postgres({ structure: './sql/warehouse' });

const books = postgres({
    settings: { work_mem: 4096, statement_timeout: '2s', jit: false },
    extensions: ['btree_gin', { version: '0.8.7', name: 'vector' }],
    structure: './sql/ledger',
});

export const bills = queue('invoices', { database: main });

export const accounts = app('billing', node('./apps/billing'), {
    processes: { work: { port: 4000, entry: ['work.js'] } },
    resources: { imports: queue({ database: archive }), invoices: receive(bills, { database: books }), warehouse: archive, ledger: books },
});

export const store = app('shop', node('./apps/shop', { env: { MODE: 'standard' } }), {
    processes: { fill: { run: { seed: main } }, web: { port: 3000 } },
    settings: { beta: false, retries: 3, region: 'eu' },
    resources: { billing: accounts.processes.work, invoices: bills, db: main },
});

export const letters = queue('letters');

export const post = app('mail', node('./apps/mail'), { resources: { letters: receive(letters) } });

export const host = machine('primary', aws.ec2({ zone: 'us-east-1a', region: 'us-east-1', instanceType: 'c8g.large' }));

export const shared = (...serves: [App, ...App[]]) => instance('postgres', 'development', { serves });
