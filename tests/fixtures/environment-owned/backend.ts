import { backend, environment, machine, ssh } from 'zirbana';
import { backblaze } from 'zirbana/backblaze';
import { doppler } from 'zirbana/doppler';

const box = machine('box', ssh({ host: '203.0.113.7' }));

export default backend('tools', {
    account: { secrets: doppler.project('tools'), store: backblaze.b2('tools-state') },
    environments: [environment('home', { machines: [box] })],
});
