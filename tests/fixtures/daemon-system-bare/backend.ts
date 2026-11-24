import { backend, daemon } from 'zirbana';

export default backend('tools', {
    local: { daemons: [daemon('sync', { command: ['/opt/sync/sync', '--watch'], scope: 'system' })] },
});
