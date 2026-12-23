// --- [DECLARATIONS] -------------------------------------------------------------------

import {written} from "../../kernel.ts";

function vps(options: import("../zirbana.ts").HostingerVps): {
    readonly "hostinger.vps": import("../zirbana.ts").HostingerVps;
} {
    return written({ "hostinger.vps": { ...options } });
}

/** @param price The catalog price item ID including the selected currency and prepaid term. */
function order(price: string, template: number, options: Omit<import("../zirbana.ts").HostingerLaunch, "price" | "template"> = {}): {
    readonly "hostinger.order": import("../zirbana.ts").HostingerLaunch;
} {
    return written({ "hostinger.order": { ...options, price: price, template: template } });
}

export const hostinger: { readonly vps: typeof vps; readonly order: typeof order } = { vps, order };
