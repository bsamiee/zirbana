import { app, backend, node } from 'zirbana';

export default backend('studio', { apps: [app('portfolio', node('./apps/portfolio'))] });
