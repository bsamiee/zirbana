import { app, backend, node, postgres } from 'zirbana';

export default backend('studio', { apps: [app('portfolio', node('./apps/portfolio'), { needs: { db: postgres() } })] });
