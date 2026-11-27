import { backend, cache, container, daemon, environment, instance, machine, place, ssh, stable } from 'zirbana';
import { cloudflare } from 'zirbana/cloudflare';
import { tailscale } from 'zirbana/tailscale';

const one = machine('one', ssh({ host: '10.0.0.1' }));
const two = machine('two', ssh({ host: 'two.fleet.example', user: 'ops' }));
const three = machine('three', ssh({ host: '2001:db8::3' }));
const sessions = instance(cache, 'sessions');
const search = container('search', { image: 'busybox:1.37.0', port: 7700, lifetime: stable() });
const exporter = daemon('exporter', { command: ['exporter'] });

export default backend('studio', {
    network: tailscale.tailnet(),
    forms: [cloudflare.r2()],
    environments: [
        environment('fleet', {
            machines: [one, two, three],
            scheduling: 'cluster',
            instances: [sessions],
            place: [place(sessions, { on: two }), place(search, { on: [two, three], replicas: 2 }), place(exporter)],
            containers: [search],
            daemons: [exporter],
        }),
    ],
});
