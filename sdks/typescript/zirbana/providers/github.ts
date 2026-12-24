// --- [DECLARATIONS] --------------------------------------------------------------------

import {refer, written} from "#/values";

export type Delivery = {
    readonly "github.delivery": import("#/definition").GitHubDelivery;
};

/**
 * GitHub delivery settings. By default, use the Git repository's origin and default branch.
 *
 * @param production Environment deployed when a revision reaches the production branch.
 */
function delivery(production: import("#/definition").Environment, options: Omit<import("#/definition").GitHubDelivery, "production"> = {}): {
    readonly "github.delivery": import("#/definition").GitHubDelivery;
} {
    return written({ "github.delivery": { ...options, production: refer<`environment:${string}`>(production, { kinds: ["environment"] }, "github.delivery", "production") } });
}

export const github: { readonly delivery: typeof delivery } = { delivery };
