import { app, backend, bucket, container, daemon, environment, file, files, identity, instance, machine, node, place, postgres, queue, receive, route, secret, set, setting, ssh } from 'zirbana';
import { cloudflare } from 'zirbana/cloudflare';
import { doppler } from 'zirbana/doppler';
import { tailscale } from 'zirbana/tailscale';

const uploads = queue('uploads', { retention: '7d' });

const portfolio = app('portfolio', node('./apps/portfolio'), {
    needs: { uploads },
    settings: { logLevel: setting('info'), stripeKey: secret() },
    processes: { web: { entry: ['dist/server.js'], port: 3000 }, work: { entry: ['dist/work.js'] } },
});
const resize = app('resize', node('./apps/resize'), { needs: { inbox: receive(uploads) }, processes: { work: { entry: ['dist/work.js'] } } });
const docs = app('docs', files('./apps/docs/public'));

const web = machine('web', ssh({ host: '203.0.113.7', user: 'deploy' }));
const box = machine('box', ssh({ host: 'box.example.com', user: 'ops' }));
const search = container('search', { image: 'busybox:1.37.0', port: 8080, keep: { restart: 'always', ready: { http: '/health' } } });
const exporter = daemon('exporter', { command: ['exporter'], binary: file('./bin/exporter'), keep: { restart: 'always', ready: { http: ':9100/metrics', within: '30s' } } });
const main = instance(postgres, 'main', { major: 19, move: 'logical' });

export default backend('studio', {
    network: tailscale.tailnet(),
    forms: [cloudflare.r2(), doppler.project()],
    apps: [portfolio, resize, docs],
    environments: [
        environment('production', {
            zone: cloudflare.zone('example.com'),
            label: 'live',
            machines: [web, box],
            scheduling: 'machine',
            instances: [main, instance(postgres, 'jobs', { serves: [resize] })],
            apps: [portfolio, resize],
            place: [
                place(portfolio.processes.work, { on: [web, box], replicas: 3 }),
                place(search, { on: box }),
                place(exporter, { on: box }),
                place(main, { on: box }),
                place(bucket, { on: cloudflare.r2() }),
                place(identity),
            ],
            routes: [
                route(portfolio.processes.web),
                route(search, { subdomain: 'search' }),
                route(portfolio.processes.web, { subdomain: 'www.app', path: '/portfolio', timeout: '1m', zone: cloudflare.zone('example.org') }),
                route(identity, { subdomain: 'login' }),
            ],
            settings: [set(portfolio, { logLevel: 'warn' })],
            containers: [search],
            daemons: [exporter],
            window: { weekdays: ['sat', 'sun'], start: 22, end: 4 },
        }),
    ],
    timeout: '45m',
});
