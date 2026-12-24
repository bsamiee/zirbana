// --- [DECLARATIONS] --------------------------------------------------------------------

import {written} from "#/values";

/** @param endpoint Management API root, including its API path. Hosted and self-managed endpoints use the same contract. */
function network(endpoint: string, options: {
    readonly credential?: string;
} = {}): {
    readonly "netbird.network": {
        readonly credential?: string;
        /** Management API root, including its API path. Hosted and self-managed endpoints use the same contract. */
        readonly endpoint: string;
    };
} {
    return written("Mesh", { "netbird.network": { ...options, endpoint } });
}

export const netbird: { readonly network: typeof network } = { network };
