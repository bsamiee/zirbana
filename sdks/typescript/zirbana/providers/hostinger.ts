// --- [DECLARATIONS] --------------------------------------------------------------------

import {build} from "#/values";

/** Purchase and set up a prepaid VPS in the selected data center. */
export type Order = {
    readonly paymentMethod?: number;
    readonly postInstallScript?: number;
    /** The catalog price item ID including the selected currency and prepaid term. */
    readonly price: string;
    readonly template: number;
};

/** A VPS plan in the Hostinger billing catalog. Without `order`, the plan prices the offering and creates nothing. */
export type Vps = {
    /** Credential variable prefix for Hostinger. */
    readonly credential?: string;
    /** The VPS data center ID. Omit it to discover every VPS data center the account can see. Required with `order`. */
    readonly dataCenter?: number;
    readonly order?: Order;
    /** The billing catalog item ID of the VPS plan. */
    readonly plan: string;
};

/** A VPS plan in the Hostinger billing catalog. Without `order`, the plan prices the offering and creates nothing. */
function vps(options: Vps): {
    readonly "hostinger.vps": Vps;
};
function vps(...stated: unknown[]): unknown {
    return build({"builder":"hostinger.vps","kind":"Capacity","tag":"hostinger.vps"}, stated);
}

export const hostinger: { readonly vps: typeof vps } = { vps };
