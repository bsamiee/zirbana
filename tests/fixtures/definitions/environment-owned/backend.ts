import { backend, environment, machine, ssh } from 'zirbana';
import { cloudflare } from 'zirbana/cloudflare';
import { tailscale } from 'zirbana/tailscale';

const box = machine('box', ssh({ host: '203.0.113.7' }));

export default backend('tools', { network: tailscale.tailnet(), forms: [cloudflare.r2()], environments: [environment('home', { machines: [box] })] });
