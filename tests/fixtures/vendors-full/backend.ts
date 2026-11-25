import { backend, environment, machine, rustfs } from 'zirbana';
import { backblaze } from 'zirbana/backblaze';
import { cloudflare } from 'zirbana/cloudflare';
import { digitalocean } from 'zirbana/digitalocean';
import { doppler } from 'zirbana/doppler';
import { github } from 'zirbana/github';
import { tailscale } from 'zirbana/tailscale';

export default backend('studio', {
    account: {
        repository: github.repository({ visibility: 'private', merge: 'rebase' }),
        zones: [cloudflare.zone('example.com'), cloudflare.zone('docs.example.org')],
        network: tailscale.tailnet(),
        secrets: doppler.project('studio'),
        store: cloudflare.r2('studio-state'),
    },
    environments: [
        environment('production', {
            machines: [machine('web', digitalocean.server({ size: '<plan>', region: '<region>' }))],
            forms: [backblaze.b2()],
            members: [rustfs()],
            backup: cloudflare.r2('studio-backup'),
        }),
    ],
});
