import { backend, container, daemon, expiring } from 'zirbana';

export default backend('tools', {
    local: {
        docker: { cpus: 4, memory: '8GiB', start: 'login' },
        containers: [container('scratch', { image: 'busybox:1.37.0', lifetime: expiring('2d', { renew: 'activity' }) })],
        daemons: [daemon('sync', { command: ['/opt/sync/sync', '--watch'], keep: { start: 'login', restart: 'on-failure' } })],
    },
});
