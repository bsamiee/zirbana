// --- [DECLARATIONS] -------------------------------------------------------------------

import {written} from "../../kernel.ts";

/** @param endpoint Management API root, including its API path. Hosted and self-managed endpoints use the same contract. */
function network(endpoint: string): {
    readonly "netbird.network": {
        /** Management API root, including its API path. Hosted and self-managed endpoints use the same contract. */
        readonly endpoint: string;
    };
} {
    return written({ "netbird.network": { endpoint: endpoint } });
}

export const netbird: { readonly network: typeof network } = { network };
