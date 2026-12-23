// --- [DECLARATIONS] -------------------------------------------------------------------

import {written} from "../values.ts";

/**
 * A bucket of Backblaze B2, in the region its key's account fixes, which holds a backup alone and serves no app's object storage. Its name takes 6 to 63 lowercase letters, digits, and hyphens, with no hyphen at either end, never starting `b2-`, unique across every account.
 *
 * @param bucket Name of the bucket, held as written for its provider to refuse.
 */
function b2(bucket: string, options: Omit<import("../definition.ts").AccountBucket, "bucket"> = {}): {
    readonly "backblaze.b2": import("../definition.ts").AccountBucket;
} {
    return written({ "backblaze.b2": { ...options, bucket: bucket } });
}

export const backblaze: { readonly b2: typeof b2 } = { b2 };
