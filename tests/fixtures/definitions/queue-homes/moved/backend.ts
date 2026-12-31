import { backend, environment, ingress, instance, local, place, route } from 'zirbana';
import { aws } from 'zirbana/aws';
import { azure } from 'zirbana/azure';
import { cloudflare } from 'zirbana/cloudflare';
import { accounts, bound, desk, grants, host, index, letters, post, shared, store } from './parts.ts';

const server = instance('postgres', 'accounts', {
    hosted: azure.flexibleServer({ size: 'Standard_D2s_v3', tier: 'GeneralPurpose', region: 'westus2', resourceGroup: 'accounts', subscription: 'data-team' }),
    serves: [accounts, letters],
});

const live = environment('production', route(store.processes.web), route(post, { subdomain: 'mail' }), place(accounts, { on: host }), server, bound, ...grants, ingress(host), index, host, {
    apps: [accounts, store, post, desk],
    zone: cloudflare.zone('example.com'),
});

export default backend('studio', live, store, local(shared(accounts, store)), accounts, post, desk, environment('preview', index, { apps: [accounts, store] }), {
    hosted: [aws.objectStorage({ region: 'eu-west-1' })],
    state: cloudflare.r2('studio-state'),
});
