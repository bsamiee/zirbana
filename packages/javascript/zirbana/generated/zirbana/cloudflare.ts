// --- [DECLARATIONS] -------------------------------------------------------------------

import {named, written} from "../../kernel.ts";

/** Cloudflare R2 for app object storage. */
function r2(): "cloudflare.r2";
/**
 * A bucket of Cloudflare R2.
 *
 * @param bucket Name of the bucket: 3 to 63 lowercase letters, digits, and hyphens, with no hyphen at either end, unique within its account.
 */
function r2(bucket: string): {
    readonly "cloudflare.r2": import("../zirbana.ts").CloudflareR2;
};
function r2(bucket?: string): "cloudflare.r2" | {
    readonly "cloudflare.r2": import("../zirbana.ts").CloudflareR2;
} {
    return bucket === undefined ? "cloudflare.r2" : written({ "cloudflare.r2": { bucket: bucket } });
}

/**
 * A Cloudflare zone, resolved by exact domain and optional account.
 *
 * @param domain The identity of the zone, including its domain.
 */
function zone(domain: string, options: Omit<import("../zirbana.ts").CloudflareZone, "id"> = {}): {
    readonly "cloudflare.zone": import("../zirbana.ts").CloudflareZone;
} {
    return written({ "cloudflare.zone": { ...options, id: named("zone", domain, "cloudflare.zone", "domain") } });
}

export const cloudflare: { readonly r2: typeof r2; readonly zone: typeof zone } = { r2, zone };
