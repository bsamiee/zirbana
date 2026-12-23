// --- [DECLARATIONS] -------------------------------------------------------------------

import {written} from "../values.ts";

function vps(options: import("../definition.ts").HostingerVps): {
    readonly "hostinger.vps": import("../definition.ts").HostingerVps;
} {
    return written({ "hostinger.vps": { ...options } });
}

/** @param price The catalog price item ID including the selected currency and prepaid term. */
function order(price: string, template: number, options: Omit<import("../definition.ts").HostingerLaunch, "price" | "template"> = {}): {
    readonly "hostinger.order": import("../definition.ts").HostingerLaunch;
} {
    return written({ "hostinger.order": { ...options, price: price, template: template } });
}

export const hostinger: { readonly vps: typeof vps; readonly order: typeof order } = { vps, order };
