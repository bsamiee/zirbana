import type { Endpoint, Identity, Queue, RelationalDatabase } from 'zirbana/connections';
import { fixtures, getDb, getInbox, resources } from './server.ts';
import { resources as published } from './guide.ts';

const { api, jobs, login, peer, retries, sent } = resources();
const db = getDb();
const reached = (database: RelationalDatabase): string => `${database.host}:${database.port}`;
export const read: readonly [string, number, boolean, string | null, number, string, Identity, 'sender', 'receiver', 'private', number] = [
    reached(db), db.port, db.tls, db.authority, retries, login.clientSecret, login, sent.role, getInbox().role, jobs.role, peer.port,
];
export const leased: readonly [RelationalDatabase, Endpoint, RelationalDatabase] = [
    fixtures.db.read({}), fixtures.app.processes.web.read({}), fixtures.app.resources.db.read({}),
];
export const whole: readonly Queue[] = [fixtures.inbox.read({}), fixtures.sent.read({}), fixtures.jobs.read({})];
// @ts-expect-error
export const unconnected: string = fixtures.app.processes['order-worker'].read({}).host;
// @ts-expect-error
db.port = 1;
// @ts-expect-error
export const received: Queue = getInbox();
// @ts-expect-error
export const anonymous: string = api.clientId;
// @ts-expect-error
export const leaked: string = published({}).login.clientSecret;
// @ts-expect-error
export const shared: string = published({}).db.password;
