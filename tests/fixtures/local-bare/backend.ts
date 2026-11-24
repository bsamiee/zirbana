import { backend, container, daemon } from 'zirbana';

export default backend('tools', {
    local: {
        containers: [container('search', { image: '<image>' })],
        daemons: [daemon('sync', { command: ['sync'] })],
    },
});
