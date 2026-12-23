// --- [DECLARATIONS] -------------------------------------------------------------------

import {refer, written} from "../../kernel.ts";

export type Delivery = {
    readonly "github.delivery": import("../zirbana.ts").GitHubDelivery;
};

/** @param production Environment to promote after a revision reaches the production branch. */
function delivery(production: import("../zirbana.ts").Environment, options: Omit<import("../zirbana.ts").GitHubDelivery, "production"> = {}): {
    readonly "github.delivery": import("../zirbana.ts").GitHubDelivery;
} {
    return written({ "github.delivery": { ...options, production: refer<`environment:${string}`>(production, { kinds: ["environment"] }, "github.delivery", "production") } });
}

export const github: { readonly delivery: typeof delivery } = { delivery };
