import { app, backend, bucket, cache, node, postgres, queue, secret, setting, stream } from 'zirbana';

const uploads = queue('uploads');
const apiUrl = setting('<url>');

export default backend('studio', {
    apps: [
        app('portfolio', node('./apps/portfolio', { build: ['pnpm', 'run', 'bundle'], cache: ['.cache'], env: { API_URL: apiUrl } }), {
            needs: {
                db: postgres({ extensions: ['vector'], structure: { folder: './sql', allow: ['<hazard>'] } }),
                files: bucket(),
                cache: cache(),
                events: stream(),
                jobs: queue(),
                uploads,
            },
            settings: { apiUrl, logLevel: setting('info'), stripeKey: secret() },
            processes: {
                web: {
                    entry: 'dist/server.js',
                    port: 3000,
                    replicas: 2,
                    keep: { start: 'manual', restart: 'on-failure', attempts: 3, ready: { http: ':3000/health', within: '30s' }, stop: { signal: 'INT', within: '20s' } },
                },
                work: { entry: 'dist/work.js', replicas: 2 },
            },
        }),
    ],
});
