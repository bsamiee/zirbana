import { backend, daemon } from 'zirbana';

const net = daemon('net', { command: ['/opt/net/net'] });

export default backend('tools', {
    local: {
        daemons: [
            daemon('sync', {
                command: ['/opt/sync/sync', '--watch'],
                scope: 'user',
                env: { LOG: 'warn' },
                cwd: '/srv/sync',
                limits: { memory: '1GiB', cpus: 2, files: 4096 },
                after: [net],
                logs: { maxSize: '100 MB' },
                keep: { start: 'login', restart: 'always', attempts: 5, ready: 'notify', stop: { signal: 'HUP', within: '45s' } },
            }),
            net,
        ],
    },
});
