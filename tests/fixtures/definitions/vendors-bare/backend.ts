import { backend, environment, machine, rustfs } from 'zirbana';
import { backblaze } from 'zirbana/backblaze';
import { cloudflare } from 'zirbana/cloudflare';
import { digitalocean } from 'zirbana/digitalocean';
import { tailscale } from 'zirbana/tailscale';

export default backend('studio', {
    network: tailscale.tailnet(),
    forms: [cloudflare.r2()],
    environments: [
        environment('production', {
            machines: [machine('web', digitalocean.server({ size: '<plan>' }))],
            members: [rustfs()],
            backup: backblaze.b2('studio-backup'),
        }),
    ],
});
