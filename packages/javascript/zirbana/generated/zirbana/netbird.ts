// --- [DECLARATIONS] -------------------------------------------------------------------

import {written} from "../../kernel.ts";

/** @param endpoint Management API root, including its API path. Hosted and self-managed endpoints use the same contract. */
function network(endpoint: string, options: {
    readonly credential?: string | null;
} = {}): {
    readonly "netbird.network": {
        readonly credential?: string | null;
        /** Management API root, including its API path. Hosted and self-managed endpoints use the same contract. */
        readonly endpoint: string;
    };
} {
    return written({ "netbird.network": { ...options, endpoint: endpoint } });
}

export const netbird: { readonly network: typeof network } = { network };
