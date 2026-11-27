import { fixtures, resources, type RelationalDatabase } from "./resources.ts";

const { db, events, files, jobs } = resources();
const port: number = db.port;
const pooled: string = db.poolUrl;
const replica: string = db.readUrl;
const encrypted: boolean = db.tls;
const store: "postgres" = jobs.store;
const streamed: "postgres" = events.store;
const retention: string = events.retention;
const { endpoint, region, forcePathStyle, requestChecksumCalculation } = files;
const addressed: { readonly forcePathStyle: true; readonly requestChecksumCalculation: "WHEN_REQUIRED" } = { forcePathStyle, requestChecksumCalculation };
const reached = (database: RelationalDatabase): string => `${database.host}:${database.port}`;
const extension: "vector" = fixtures.db.postgres.extensions[0];
// @ts-expect-error
db.poolURL;
// @ts-expect-error
db.port = 1;

export const read: readonly unknown[] = [port, pooled, replica, encrypted, store, streamed, retention, endpoint, region, addressed, reached(db), extension];
