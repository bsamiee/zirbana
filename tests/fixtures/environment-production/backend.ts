import { app, backend, container, daemon, environment, file, files, instance, machine, node, place, postgres, queue, receive, route, secret, set, setting, ssh } from 'zirbana';
import { backblaze } from 'zirbana/backblaze';
import { cloudflare } from 'zirbana/cloudflare';
import { doppler } from 'zirbana/doppler';

const uploads = queue('uploads', { retention: '7d' });

const portfolio = app('portfolio', node('./apps/portfolio'), {
    needs: { uploads },
    settings: { logLevel: setting('info'), stripeKey: secret() },
    processes: { web: { entry: 'dist/server.js', port: 3000 }, work: { entry: 'dist/work.js', replicas: 2 } },
});
const resize = app('resize', node('./apps/resize'), { needs: { inbox: receive(uploads) }, processes: { work: { entry: 'dist/work.js' } } });
const docs = app('docs', files('./apps/docs/public'));

const web = machine('web', ssh({ host: '203.0.113.7', user: 'deploy' }));
const box = machine('box', ssh({ host: 'box.example.com', user: 'ops' }));
const site = cloudflare.zone('example.com');
const org = cloudflare.zone('example.org');
const search = container('search', { image: '<image>', port: 8080, on: box, keep: { restart: 'always', ready: { http: '/health' } } });

export default backend('studio', {
    account: { zones: [site, org], secrets: doppler.project('studio'), store: backblaze.b2('studio-state') },
    apps: [portfolio, resize, docs],
    environments: [
        environment('production', {
            machines: [web, box],
            on: web,
            hosting: 'vendor',
            scheduling: 'machine',
            instances: [instance(postgres, 'main', { on: box, major: 19, keep: { stop: { within: '1m' } } }), instance(postgres, 'jobs', { serves: [resize, uploads] })],
            apps: [portfolio, resize],
            place: [place(portfolio.processes.work, box)],
            routes: [route(site, portfolio.processes.web), route(site, search, { subdomain: 'search' }), route(org, portfolio.processes.web, { subdomain: 'www.app', path: '/portfolio' })],
            settings: [set(portfolio, { logLevel: 'warn' })],
            containers: [search],
            daemons: [
                daemon('exporter', { command: ['exporter'], binary: file('./bin/exporter'), on: box, keep: { restart: 'always', ready: { http: ':9100/metrics', within: '30s' } } }),
            ],
        }),
    ],
});
