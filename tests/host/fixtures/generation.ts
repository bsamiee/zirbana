import { app, backend, node, postgres } from 'zirbana';

export default backend(
    'generation',
    app('catalog', node('./catalog'), { resources: { db: postgres({ queries: './queries', structure: './sql', extensions: ['pg_trgm'] }) } }),
    app('shop', node('./shop'), { resources: { db: postgres({ queries: './queries', structure: './sql' }) } }),
);
