// --- [DECLARATIONS] -------------------------------------------------------------------

import {written} from "../values.ts";

/**
 * Existing Backblaze B2 bucket for backups. The bucket region comes from the account credentials.
 *
 * @param bucket Provider-assigned bucket name.
 */
function b2(bucket: string, options: Omit<import("../definition.ts").AccountBucket, "bucket"> = {}): {
    readonly "backblaze.b2": import("../definition.ts").AccountBucket;
} {
    return written({ "backblaze.b2": { ...options, bucket: bucket } });
}

export const backblaze: { readonly b2: typeof b2 } = { b2 };
