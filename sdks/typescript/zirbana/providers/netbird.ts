// --- [DECLARATIONS] --------------------------------------------------------------------

import {build} from "#/values";

/** @param endpoint Management API root over HTTPS, including its API path. Hosted and self-managed endpoints use the same contract. */
function network(endpoint: string, options?: {
    readonly credential?: string;
}): {
    readonly "netbird.network": {
        readonly credential?: string;
        /** Management API root over HTTPS, including its API path. Hosted and self-managed endpoints use the same contract. */
        readonly endpoint: string;
    };
};
function network(...stated: unknown[]): unknown {
    return build({"builder":"netbird.network","kind":"Mesh","tag":"netbird.network","arguments":["endpoint"]}, stated);
}

export const netbird: { readonly network: typeof network } = { network };
