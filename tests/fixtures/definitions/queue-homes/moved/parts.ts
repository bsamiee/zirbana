import { app, type App, bucket, container, grant, granted, instance, join, json, machine, node, override, postgres, queue, receive, secret, setting } from 'zirbana';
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

const area = setting('eu');

export const store = app('shop', node('./apps/shop', { env: { MODE: 'standard' } }), {
    processes: { fill: { run: { seed: main } }, web: { port: 3000 } },
    settings: { beta: false, retries: 3, region: area },
    env: { TITLE: join`${area} at ${accounts.processes.work.host}:${accounts.processes.work.port}`, DATABASE_URL: main.poolUrl },
    resources: { billing: accounts.processes.work, invoices: bills, db: main },
});

export const letters = queue('letters', { message: { type: 'object', required: ['to'], properties: { to: { type: 'string' } } } });

export const post = app('mail', node('./apps/mail'), { settings: { region: store.setting(area) }, resources: { letters: receive(letters) } });

const [ledger, media, release] = [postgres(), bucket('media'), 3];

const audited = granted.database('audit/production/app:books/database:db');

export const desk = app('desk', node('./apps/desk'), {
    resources: { mail: post, ledger, files: media },
    settings: { token: secret('DESK_TOKEN') },
    env: {
        RELEASE: `/v${String(release).padStart(3, '0')}`,
        PORT: join`${ledger.port}`,
        AUDIT_URL: audited.readUrl,
        CONFIG: json({ none: null, half: 0.5, hosts: [ledger.host, 'b', 2, join`${ledger.host}/${ledger.database}`], empty: {}, list: [] }),
    },
});

export const bound = override(desk, { resources: { ledger: audited } });

export const grants = [grant(main, { to: ['audit/production'] }), grant(desk.resource(media), { to: ['reports/production'] })];

export const index = container('search', {
    env: { REGION: area, TOKEN: secret('SEARCH_TOKEN'), SOURCE: store.resource(main).url, MEDIA_TLS: desk.resource(media).tls },
    image: 'busybox:1.37.0',
});

export const host = machine('primary', aws.ec2({ zone: 'us-east-1a', region: 'us-east-1', instanceType: 'c8g.large' }));

export const shared = (...serves: [App, ...App[]]) => instance('postgres', 'development', { serves });
