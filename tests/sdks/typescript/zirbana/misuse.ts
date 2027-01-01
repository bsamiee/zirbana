import { app, type App, backend, cache, container, daemon, environment, granted, instance, join, json, localValue, machine, node, output, override, postgres, queue, receive, route, secret, setting } from 'zirbana';
import { aws } from 'zirbana/aws';
import type { Engine } from 'zirbana/engine';
import type { QueueDeadInput, QueueReplayInput } from 'zirbana/operations';

// --- [VALUES] --------------------------------------------------------------------------

const db = postgres();
const region = setting('eu');
const token = setting(secret());
const bills = queue('bills', { database: db });
const host = machine('primary', aws.ec2({ region: 'us-east-1', instanceType: 'c8g.large' }));
const crm = app('crm', node('crm'), { resources: { db }, processes: { web: { port: 3000 } }, settings: { region, limit: 3, beta: false, token } });
declare const engine: Engine;
declare const anyApp: App;
declare const request: ['queue-dead', QueueDeadInput] | ['queue-replay', QueueReplayInput];

// --- [ACCEPTED]

export const accepted = [
    engine.invoke(...request),
    container('search', { image: 'busybox:1.37.0', env: { URL: crm.resource(db).poolUrl, REGION: crm.setting(region), PORT: crm.processes.web.port, TOKEN: localValue(secret('TOKEN'), 'none') } }),
    node('site', { env: { LABEL: join`${region} on ${db.host}:${db.port}`, CONFIG: json({ region, hosts: [db.host, 'localhost'], retries: 3 }) }, secrets: { NPM_TOKEN: localValue(secret(), 'none') } }),
    node('site', { env: { LEDGER: granted.database('studio/production/app:books/database:db').host, API: output('studio/production/app:api/process:web', 'publicUrl') } }),
    override(crm, { settings: { region: 'us', limit: 4, beta: true, token: secret('CRM_TOKEN') }, resources: { db: { existing: 'crm' } } }),
    override(crm, { settings: { token: localValue(secret(), 'none') }, resources: { db: granted.database('studio/production/app:books/database:db') } }),
    override(anyApp, { settings: { title: 'Shop', limit: 4, token: secret() }, resources: { db: { existing: 'crm' } } }),
    environment('staging', { label: 'staging' }, host, route(crm.processes.web)),
    receive(bills),
    daemon('sync', { command: ['sync'], after: [daemon('net', { command: ['net'] })] }),
];

// --- [REFUSED]

export const refused = [
    // @ts-expect-error a login as a build argument, which everybody with the image can read
    node('site', { env: { URL: db.url } }),
    // @ts-expect-error the same in the data of one
    node('site', { env: { CONFIG: json({ replicas: [{ url: db.url }] }) } }),
    // @ts-expect-error the same in a text
    node('site', { env: { URL: join`postgres://${db.password}@${db.host}` } }),
    // @ts-expect-error a setting that holds a secret
    node('site', { env: { TOKEN: crm.setting(token) } }),
    // @ts-expect-error the password of a granted database
    node('site', { env: { LEDGER: granted.database('studio/production/app:books/database:db').password } }),
    // @ts-expect-error the password at an address
    node('site', { env: { PASSWORD: output('app:crm/database:db', 'password') } }),
    // @ts-expect-error a URL with a password in it, though that of a process is public
    node('site', { env: { URL: output('studio/production/app:books/database:db', 'url') } }),
    // @ts-expect-error a secret without a name outside a setting
    container('search', { image: 'busybox:1.37.0', env: { TOKEN: secret() } }),
    // @ts-expect-error the same inside a local value
    container('search', { image: 'busybox:1.37.0', env: { TOKEN: localValue(secret(), 'none') } }),
    // @ts-expect-error a queue without a name
    receive(queue()),
    // @ts-expect-error a queue in place of a database
    queue({ database: bills }),
    // @ts-expect-error a granted bucket for a request of a database
    override(crm, { resources: { db: granted.bucket('studio/production/bucket:media') } }),
    // @ts-expect-error a request in place of one of its outputs
    container('search', { image: 'busybox:1.37.0', env: { URL: db } }),
    // @ts-expect-error a process apart from its app
    route({ port: 3000 }),
    // @ts-expect-error text in place of a declaration
    daemon('sync', { command: ['sync'], after: ['daemon:net'] }),
    // @ts-expect-error a machine beside apps
    backend('studio', host),
    // @ts-expect-error a record no builder returned
    environment('production', { id: 'container:search', image: 'busybox:1.37.0' }),
    // @ts-expect-error a category no server has
    instance('queue', 'jobs'),
    // @ts-expect-error a cache has no replica to read from
    cache().readUrl,
    // @ts-expect-error a granted bucket has no pool
    granted.bucket('studio/production/bucket:media').poolUrl,
    // @ts-expect-error a field no bucket has
    output('studio/production/bucket:media', 'poolUrl'),
    // @ts-expect-error an option of a request is no output
    db.structure,
    // @ts-expect-error the port of a process is a number once it runs, no text
    crm.processes.web.port.length,
    // @ts-expect-error a container without an image
    container('search'),
    // @ts-expect-error a command of no program
    daemon('sync', { command: [] }),
    // @ts-expect-error an option no container has
    container('search', { image: 'busybox:1.37.0', replicas: 2 }),
    // @ts-expect-error a process its app lacks
    crm.processes.worker,
    // @ts-expect-error a request its app lacks
    override(crm, { resources: { database: { existing: 'crm' } } }),
    // @ts-expect-error a setting its app lacks
    override(crm, { settings: { reigon: 'us' } }),
    // @ts-expect-error text for a setting of whole numbers
    override(crm, { settings: { limit: 'three' } }),
    // @ts-expect-error text for a setting its app keeps secret
    override(crm, { settings: { token: 'plain' } }),
    // @ts-expect-error a secret for a setting of text
    override(crm, { settings: { region: secret() } }),
    // @ts-expect-error a local value of another type
    localValue(5432, 'postgres'),
    // @ts-expect-error listing dead letters needs only an address, replay also needs the job and finish time
    engine.invoke(request[0], { address: request[1].address }),
];
