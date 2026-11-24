import { backend, cache, container, daemon, environment, instance, machine, ssh, stable } from 'zirbana';
import { backblaze } from 'zirbana/backblaze';
import { doppler } from 'zirbana/doppler';

const one = machine('one', ssh({ host: '10.0.0.1' }));
const two = machine('two', ssh({ host: 'two.fleet.example', user: 'ops' }));
const three = machine('three', ssh({ host: '2001:db8::3' }));

export default backend('studio', {
    account: { secrets: doppler.project('studio'), store: backblaze.b2('studio-state') },
    environments: [
        environment('fleet', {
            machines: [one, two, three],
            hosting: 'self',
            scheduling: 'cluster',
            servers: [one],
            instances: [instance(cache, 'sessions', { on: two })],
            containers: [container('search', { image: '<image>', port: 7700, on: two, lifetime: stable() })],
            daemons: [daemon('exporter', { command: ['exporter'], on: three })],
        }),
    ],
});
