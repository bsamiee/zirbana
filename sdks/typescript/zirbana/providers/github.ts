// --- [DECLARATIONS] -------------------------------------------------------------------

import {refer, written} from "../values.ts";

export type Delivery = {
    readonly "github.delivery": import("../definition.ts").GitHubDelivery;
};

/** @param production Environment to promote after a revision reaches the production branch. */
function delivery(production: import("../definition.ts").Environment, options: Omit<import("../definition.ts").GitHubDelivery, "production"> = {}): {
    readonly "github.delivery": import("../definition.ts").GitHubDelivery;
} {
    return written({ "github.delivery": { ...options, production: refer<`environment:${string}`>(production, { kinds: ["environment"] }, "github.delivery", "production") } });
}

export const github: { readonly delivery: typeof delivery } = { delivery };
