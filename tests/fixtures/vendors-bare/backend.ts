import { backend, environment, machine, rustfs } from 'zirbana';
import { backblaze } from 'zirbana/backblaze';
import { cloudflare } from 'zirbana/cloudflare';
import { digitalocean } from 'zirbana/digitalocean';
import { doppler } from 'zirbana/doppler';
import { tailscale } from 'zirbana/tailscale';

export default backend('studio', {
    account: {
        zones: [cloudflare.zone('example.com')],
        network: tailscale.tailnet(),
        secrets: doppler.project('studio'),
        store: backblaze.b2('studio-state'),
    },
    environments: [
        environment('production', {
            machines: [machine('web', digitalocean.server({ size: '<plan>' }))],
            forms: [cloudflare.r2()],
            members: [rustfs()],
            backup: backblaze.b2('studio-backup'),
        }),
    ],
});
