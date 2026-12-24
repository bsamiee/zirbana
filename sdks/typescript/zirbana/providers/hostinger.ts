// --- [DECLARATIONS] --------------------------------------------------------------------

import {written} from "#/values";

/** A VPS plan in the Hostinger billing catalog. */
function vps(options: import("#/definition").HostingerVps): {
    readonly "hostinger.vps": import("#/definition").HostingerVps;
} {
    return written({ "hostinger.vps": { ...options } });
}

/**
 * Order and set up a prepaid VPS in the selected data center.
 *
 * @param price The catalog price item ID including the selected currency and prepaid term.
 */
function order(price: string, template: number, options: Omit<import("#/definition").HostingerLaunch, "price" | "template"> = {}): {
    readonly "hostinger.order": import("#/definition").HostingerLaunch;
} {
    return written({ "hostinger.order": { ...options, price: price, template: template } });
}

export const hostinger: { readonly vps: typeof vps; readonly order: typeof order } = { vps, order };
