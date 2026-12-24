// --- [DECLARATIONS] --------------------------------------------------------------------

import {named, written} from "#/values";

export type Edge = {
    readonly "cloudflare.tunnel": import("#/definition").Tunnel;
};

type R2Options = Omit<import("#/definition").AccountBucket, "bucket">;

/** Cloudflare R2 for app object storage. Provisioning is unavailable. */
function r2(): "cloudflare.r2";
/**
 * Existing Cloudflare R2 bucket. Authenticate with R2 S3 credentials.
 *
 * @param bucket Provider-assigned bucket name.
 */
function r2(bucket: string, options?: R2Options): {
    readonly "cloudflare.r2": import("#/definition").AccountBucket;
};
function r2(bucket?: string, options: R2Options = {}): "cloudflare.r2" | {
    readonly "cloudflare.r2": import("#/definition").AccountBucket;
} {
    return bucket === undefined ? "cloudflare.r2" : written({ "cloudflare.r2": { ...options, bucket: bucket } });
}

function tunnel(options: import("#/definition").Tunnel = {}): {
    readonly "cloudflare.tunnel": import("#/definition").Tunnel;
} {
    return written({ "cloudflare.tunnel": { ...options } });
}

/**
 * Cloudflare zone located by exact domain and optional account.
 *
 * @param domain Zone domain, serialized as `zone:<domain>`.
 */
function zone(domain: string, options: Omit<import("#/definition").CloudflareZone, "id"> = {}): {
    readonly "cloudflare.zone": import("#/definition").CloudflareZone;
} {
    return written({ "cloudflare.zone": { ...options, id: named("zone", domain, "cloudflare.zone", "domain") } });
}

export const cloudflare: { readonly r2: typeof r2; readonly tunnel: typeof tunnel; readonly zone: typeof zone } = { r2, tunnel, zone };
