import { backend, container, daemon, file } from 'zirbana';

export default backend('tools', {
    local: {
        daemons: [daemon('exporter', { command: ['exporter'], binary: file('./bin/exporter'), keep: { restart: 'always', ready: { http: ':9100/metrics', within: '30s' } } })],
        containers: [container('search', { image: 'busybox:1.37.0', keep: { restart: 'always', ready: { http: ':8080/health' } } })],
    },
});
