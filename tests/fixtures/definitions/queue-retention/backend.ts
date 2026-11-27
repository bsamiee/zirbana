import { app, backend, node, queue, receive } from 'zirbana';

const uploads = queue('uploads', { retention: '30d' });

export default backend('studio', {
    apps: [
        app('portfolio', node('./apps/portfolio'), { needs: { jobs: queue({ retention: '1d' }), mail: queue(), uploads } }),
        app('resize', node('./apps/resize'), { needs: { inbox: receive(uploads), thumbs: receive(queue('thumbs')) } }),
    ],
});
