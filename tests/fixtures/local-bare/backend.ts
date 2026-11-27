import { backend, container, daemon } from 'zirbana';

export default backend('tools', {
    local: {
        containers: [container('search', { image: 'busybox:1.37.0' })],
        daemons: [daemon('sync', { command: ['sync'] })],
    },
});
