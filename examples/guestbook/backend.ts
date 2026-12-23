import { app, backend, environment, machine, node, postgres, ssh } from 'zirbana';

// --- [VALUES] --------------------------------------------------------------------------

const db = postgres({
    structure: './sql',
    extensions: ['pg_stat_statements', 'pg_trgm'],
    settings: { statement_timeout: '3s', jit: false },
});

const api = app('api', node('./api'), {
    needs: { db },
    processes: { web: { entry: ['node', 'server.ts'], port: 8080, keep: { ready: { http: '/' } } } },
});

const web = machine('web', ssh({
    host: process.env.GUESTBOOK_HOST ?? '127.0.0.1',
    port: Number(process.env.GUESTBOOK_PORT ?? 22),
    user: process.env.GUESTBOOK_USER ?? 'root',
}));

// --- [COMPOSITION] ---------------------------------------------------------------------

export default backend('guestbook', {
    apps: [api],
    environments: [environment('production', { machines: [web] })],
});
