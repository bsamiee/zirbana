// --- [DECLARATIONS] -------------------------------------------------------------------

import {written} from "../values.ts";

/**
 * A bucket of Backblaze B2, which holds a backup alone and serves no app's object storage.
 *
 * @param bucket Name of the bucket: 6 to 63 lowercase letters, digits, and hyphens, with no hyphen at either end, never starting `b2-`, unique across every account.
 */
function b2(bucket: string, options: Omit<import("../definition.ts").BackblazeB2, "bucket"> = {}): {
    readonly "backblaze.b2": import("../definition.ts").BackblazeB2;
} {
    return written({ "backblaze.b2": { ...options, bucket: bucket } });
}

export const backblaze: { readonly b2: typeof b2 } = { b2 };
