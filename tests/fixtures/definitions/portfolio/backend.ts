import { app, backend, bucket, cache, kv, node, postgres, queue, receive, secret, setting, stream } from 'zirbana';

const uploads = queue('uploads');
const apiUrl = setting('<url>');

export default backend('studio', {
    apps: [
        app('portfolio', node('./apps/portfolio', { build: ['pnpm', 'run', 'bundle'], cache: ['.cache'], env: { API_URL: apiUrl } }), {
            needs: {
                db: postgres({ extensions: ['vector'], structure: { folder: './sql', allow: ['<hazard>'] } }),
                files: bucket(),
                media: bucket({ public: true, cors: ['https://example.com', 'http://localhost:3000'], expire: '30d', versions: true }),
                cache: cache(),
                sessions: kv(),
                events: stream(),
                jobs: queue(),
                uploads: receive(uploads),
            },
            settings: { apiUrl, logLevel: setting('info'), stripeKey: secret() },
            processes: {
                web: {
                    entry: ['dist/server.js'],
                    port: 3000,
                    memory: '512MiB',
                    cpus: 2,
                    keep: { ready: { http: ':3000/health', within: '30s' }, stop: { signal: 'INT', within: '20s' } },
                },
                work: { entry: ['node', 'dist/work.js'], once: true, gpus: 1 },
            },
        }),
    ],
});
