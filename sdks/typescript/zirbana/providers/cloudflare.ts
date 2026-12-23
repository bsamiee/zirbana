// --- [DECLARATIONS] -------------------------------------------------------------------

import {named, written} from "../values.ts";

export type Edge = {
    readonly "cloudflare.tunnel": import("../definition.ts").Tunnel;
};

type R2Options = Omit<import("../definition.ts").CloudflareR2, "bucket">;

/** Cloudflare R2 for app object storage. */
function r2(): "cloudflare.r2";
/**
 * A bucket of Cloudflare R2.
 *
 * @param bucket Name of the bucket: 3 to 63 lowercase letters, digits, and hyphens, with no hyphen at either end, unique within its account.
 */
function r2(bucket: string, options?: R2Options): {
    readonly "cloudflare.r2": import("../definition.ts").CloudflareR2;
};
function r2(bucket?: string, options: R2Options = {}): "cloudflare.r2" | {
    readonly "cloudflare.r2": import("../definition.ts").CloudflareR2;
} {
    return bucket === undefined ? "cloudflare.r2" : written({ "cloudflare.r2": { ...options, bucket: bucket } });
}

function tunnel(options: import("../definition.ts").Tunnel = {}): {
    readonly "cloudflare.tunnel": import("../definition.ts").Tunnel;
} {
    return written({ "cloudflare.tunnel": { ...options } });
}

/**
 * A Cloudflare zone, resolved by exact domain and optional account.
 *
 * @param domain The identity of the zone, including its domain.
 */
function zone(domain: string, options: Omit<import("../definition.ts").CloudflareZone, "id"> = {}): {
    readonly "cloudflare.zone": import("../definition.ts").CloudflareZone;
} {
    return written({ "cloudflare.zone": { ...options, id: named("zone", domain, "cloudflare.zone", "domain") } });
}

export const cloudflare: { readonly r2: typeof r2; readonly tunnel: typeof tunnel; readonly zone: typeof zone } = { r2, tunnel, zone };
