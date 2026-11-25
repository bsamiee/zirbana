import { backend, environment, machine, rustfs } from 'zirbana';
import { backblaze } from 'zirbana/backblaze';
import { cloudflare } from 'zirbana/cloudflare';
import { digitalocean } from 'zirbana/digitalocean';
import { doppler } from 'zirbana/doppler';
import { tailscale } from 'zirbana/tailscale';

export default backend('studio', {
    network: tailscale.tailnet(),
    forms: [cloudflare.r2(), doppler.project()],
    environments: [
        environment('production', {
            zone: cloudflare.zone('example.com'),
            machines: [machine('web', digitalocean.server({ size: '<plan>', region: '<region>' }))],
            forms: [backblaze.b2()],
            members: [rustfs()],
            backup: cloudflare.r2('studio-backup'),
        }),
    ],
});
