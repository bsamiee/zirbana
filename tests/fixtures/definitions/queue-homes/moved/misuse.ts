import { app, backend, cache, connectionField, container, daemon, environment, files, instance, join, node, override, postgres, queue, receive, route, secret } from 'zirbana';
import type { Engine } from 'zirbana/engine';
import type { QueueDeadInput, QueueReplayInput } from 'zirbana/operations';
import { bills, host, store } from './parts.ts';

const crm = app('crm', node('crm'), { resources: { db: postgres() }, processes: { web: { port: 3000 } }, settings: { region: 'eu', limit: 3, beta: false, token: secret() } });
declare const key: 'db' | 'billing';
declare const browser: boolean;
declare const engine: Engine;
declare const request: ['queue dead', QueueDeadInput] | ['queue replay', QueueReplayInput];
const site = app('site', browser ? files('public') : node('site'), { resources: { db: postgres() } });
const resources = browser ? { service: postgres() } : { service: cache() };

export const accepted = [
    engine.invoke(...request),
    connectionField(key, 'url', { app: store }),
    connectionField('db', 'host', { app: site }),
    app('utility', node('utility'), { resources, env: { ENDPOINT: join([connectionField('service', 'host'), ':', connectionField('service', 'port')]) } }),
    environment('staging', { label: 'staging' }, host, route(crm.processes.web)),
    override(crm, { settings: { region: 'us', limit: 4, beta: true }, resources: { db: { existing: 'crm' } } }),
];

export const refused = [
    // @ts-expect-error listing dead letters needs only an address, replay also needs the job and finish time
    engine.invoke(request[0], { address: request[1].address }),
    // @ts-expect-error a process has no connection pool
    connectionField(key, 'poolUrl', { app: store }),
    // @ts-expect-error a static site cannot read database credentials
    connectionField('db', 'password', { app: site }),
    // @ts-expect-error a joined process value must also work when the resource is a cache
    app('utility', node('utility'), { resources: { service: browser ? postgres() : cache() }, processes: { web: { env: { URL: join(['db=', connectionField('service', 'poolUrl')]) } } } }),
    // @ts-expect-error selecting a resource map must keep only the fields shared by its alternatives
    app('utility', node('utility'), { resources, env: { URL: join(['db=', join([connectionField('service', 'poolUrl')])]) } }),
    // @ts-expect-error a process apart from its app
    route({ port: 3000 }),
    // @ts-expect-error a process its app lacks
    route(store.processes.worker),
    // @ts-expect-error a queue without a name
    receive(queue()),
    // @ts-expect-error a queue as a database
    queue({ database: bills }),
    // @ts-expect-error a container without an image
    container('search'),
    // @ts-expect-error an option no container has
    container('search', { image: 'busybox:1.37.0', replicas: 2 }),
    // @ts-expect-error text in place of a declaration
    daemon('sync', { command: ['sync'], after: ['daemon:net'] }),
    // @ts-expect-error a command of no program
    daemon('sync', { command: [] }),
    // @ts-expect-error a category no server has
    instance('queue', 'jobs'),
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
];
