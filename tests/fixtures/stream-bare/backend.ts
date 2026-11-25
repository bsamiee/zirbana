import { app, backend, node, stream } from 'zirbana';

export default backend('studio', {
    apps: [app('portfolio', node('./apps/portfolio'), { needs: { events: stream() } })],
});
