// --- [DECLARATIONS] --------------------------------------------------------------------

import {build} from "#/values";

/** Publish the route through a Cloudflare tunnel. */
export type CloudflareTunnel = {
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<import("#/definition").Address>;
    /** Enable Cloudflare caching where the origin's response permits it. */
    readonly cache?: boolean;
    /** Credential prefix for the account managing this tunnel. */
    readonly credential?: string;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
};

export type CloudflareZone = {
    /** The Cloudflare account ID. Omit it when the credential can read exactly one zone with this domain. */
    readonly account?: string;
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<import("#/definition").Address>;
    readonly credential?: string;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string;
    /** Zone domain, serialized as `zone:<domain>`. */
    readonly id: `zone:${string}`;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
};

/** Publish the route through a Cloudflare tunnel. */
function tunnel(options?: CloudflareTunnel): {
    readonly "cloudflare.tunnel": CloudflareTunnel;
};
function tunnel(...stated: unknown[]): unknown {
    return build({"builder":"cloudflare.tunnel","kind":"Edge","tag":"cloudflare.tunnel"}, stated);
}

/** Cloudflare R2 for app object storage. Provisioning is unavailable. */
function objectStorage(): {
    readonly "cloudflare.objectStorage": Record<string, never>;
};
function objectStorage(...stated: unknown[]): unknown {
    return build({"builder":"cloudflare.objectStorage","kind":"HostedService","tag":"cloudflare.objectStorage"}, stated);
}

/**
 * Existing Cloudflare R2 bucket. Authenticate with R2 S3 credentials.
 *
 * @param bucket Provider-assigned bucket name.
 */
function r2(bucket: string, options?: Omit<import("#/definition").AccountBucket, "bucket">): {
    readonly "cloudflare.r2": import("#/definition").AccountBucket;
};
function r2(...stated: unknown[]): unknown {
    return build({"builder":"cloudflare.r2","kind":"Store","tag":"cloudflare.r2","arguments":["bucket"]}, stated);
}

/**
 * Cloudflare zone located by exact domain and optional account.
 *
 * @param domain Zone domain, serialized as `zone:<domain>`.
 */
function zone(domain: string, options?: Omit<CloudflareZone, "id">): {
    readonly "cloudflare.zone": CloudflareZone;
};
function zone(...stated: unknown[]): unknown {
    return build({"builder":"cloudflare.zone","kind":"Zone","tag":"cloudflare.zone","arguments":["id"],"identity":["id","zone"]}, stated);
}

export const cloudflare: { readonly tunnel: typeof tunnel; readonly objectStorage: typeof objectStorage; readonly r2: typeof r2; readonly zone: typeof zone } = { tunnel, objectStorage, r2, zone };
