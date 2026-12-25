import { app, backend, container, daemon, environment, instance, node, override, place, postgres, queue, receive, route, secret, type Supervision } from 'zirbana';
import { bills, host, store } from './parts.ts';

const crm = app('crm', node('crm'), { resources: { db: postgres() }, processes: { web: { port: 3000 } }, settings: { region: 'eu', limit: 3, beta: false, token: secret() } });

export const accepted = [
    environment('staging', { label: 'staging' }, host, route(crm.processes.web)),
    override(crm, { settings: { region: 'us', limit: 4, beta: true }, resources: { db: { existing: 'crm' } } }),
    daemon('sync', { command: ['sync'], after: [daemon('net', { command: ['net'] })] }),
];

export const refused = [
    // @ts-expect-error a process apart from its app
    route({ port: 3000 }),
    // @ts-expect-error a process apart from its app
    place({ port: 3000 }, { on: host }),
    // @ts-expect-error a process its app lacks
    route(store.processes.worker),
    // @ts-expect-error a queue without a name
    receive(queue()),
    // @ts-expect-error a queue as a database
    receive(bills, { database: bills }),
    // @ts-expect-error a queue as a database
    queue({ database: bills }),
    // @ts-expect-error a container without an image
    container('search', {}),
    // @ts-expect-error an option no container has
    container('search', { image: 'busybox:1.37.0', replicas: 2 }),
    // @ts-expect-error a container among daemons
    daemon('sync', { command: ['sync'], after: [container('search', { image: 'busybox:1.37.0' })] }),
    // @ts-expect-error text in place of a declaration
    daemon('sync', { command: ['sync'], after: ['daemon:net'] }),
    // @ts-expect-error a daemon of no program
    daemon('sync', { command: [] }),
    // @ts-expect-error a category no server has
    instance('queue', 'jobs'),
    // @ts-expect-error a request among the parts of an environment
    environment('production', postgres()),
    // @ts-expect-error a machine beside apps
    backend('studio', host),
    // @ts-expect-error an option no process has
    app('crm', node('crm'), { processes: { web: { command: ['node'] } } }),
    // @ts-expect-error a setting its app lacks
    override(crm, { settings: { reigon: 'us' } }),
    // @ts-expect-error text for a setting of whole numbers
    override(crm, { settings: { limit: 'three' } }),
    // @ts-expect-error a value for a setting its app keeps secret
    override(crm, { settings: { token: 'plain' } }),
    // @ts-expect-error a request its app lacks
    override(crm, { resources: { database: { existing: 'crm' } } }),
    // @ts-expect-error a record no builder returned
    environment('production', { id: 'container:search', image: 'busybox:1.37.0' }),
    // @ts-expect-error an option of its app
    backend('studio', crm, { settings: { region: 'eu' } }),
    // @ts-expect-error a word outside its list
    { restart: 'sometimes' } satisfies Supervision,
];
