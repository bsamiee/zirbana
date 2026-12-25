import { backend, environment, instance, local, place, route } from 'zirbana';
import { aws } from 'zirbana/aws';
import { azure } from 'zirbana/azure';
import { cloudflare } from 'zirbana/cloudflare';
import { accounts, bills, host, shared, store } from './parts.ts';

const server = instance('postgres', 'accounts', {
    hosted: azure.flexibleServer({ size: 'Standard_D2s_v3', tier: 'GeneralPurpose', region: 'westus2', subscription: 'data-team' }),
    serves: [accounts, bills],
});

const live = environment('production', route(store.processes.web), place(accounts.processes.work, { on: host }), server, host, {
    apps: [accounts, store],
    zone: cloudflare.zone('example.com'),
});

export default backend('studio', live, store, local(shared(accounts, store)), accounts, {
    hosted: [aws.objectStorage({ region: 'eu-west-1' })],
    state: cloudflare.r2('studio-state'),
});
