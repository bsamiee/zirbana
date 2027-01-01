// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

// --- [DECLARATIONS] --------------------------------------------------------------------

import type * as definition from "#definition";
import * as values from "#values";

/** Publish the route through a Cloudflare tunnel. */
export interface Tunnel extends values.Declared<"cloudflare.tunnel"> {}

export type TunnelOptions = {
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<definition.Address>;
    /** Enable Cloudflare caching where the origin's response permits it. */
    readonly cache?: boolean;
    /** Credential prefix for the account managing this tunnel. */
    readonly credential?: string;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
};

/** Publish the route through a Cloudflare tunnel. */
function tunnel(options?: TunnelOptions): Tunnel;
function tunnel(...stated: unknown[]): unknown {
    return values.build({"builder":"cloudflare.tunnel","kind":"Exposure","tag":"cloudflare.tunnel"}, stated);
}

/** Cloudflare R2 for app object storage. Provisioning is unavailable. */
function objectStorage(): definition.HostedService;
function objectStorage(...stated: unknown[]): unknown {
    return values.build({"builder":"cloudflare.objectStorage","kind":"HostedService","tag":"cloudflare.objectStorage"}, stated);
}

export type R2Options = {
    /** Credential variable prefix for the bucket's account. */
    readonly credential?: string;
};

/**
 * Existing Cloudflare R2 bucket. Authenticate with R2 S3 credentials.
 *
 * @param bucket Provider-assigned bucket name.
 */
function r2(bucket: string, options?: R2Options): definition.Store;
function r2(...stated: unknown[]): unknown {
    return values.build({"arguments":["bucket"],"builder":"cloudflare.r2","kind":"Store","tag":"cloudflare.r2"}, stated);
}

export type ZoneOptions = {
    /** The Cloudflare account ID. Omit it when the credential can read exactly one zone with this domain. */
    readonly account?: string;
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<definition.Address>;
    readonly credential?: string;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
};

/**
 * Cloudflare zone located by exact domain and optional account.
 *
 * @param domain Domain of the zone. The document writes it as `zone:<domain>`.
 */
function zone(domain: string, options?: ZoneOptions): definition.Zone;
function zone(...stated: unknown[]): unknown {
    return values.build({"arguments":["id"],"builder":"cloudflare.zone","converted":{"id":{"address":"zone"}},"kind":"Zone","tag":"cloudflare.zone"}, stated);
}

export const cloudflare = { tunnel, objectStorage, r2, zone };
