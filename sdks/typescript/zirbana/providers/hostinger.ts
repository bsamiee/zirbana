// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

// --- [DECLARATIONS] --------------------------------------------------------------------

import { build } from "#values";
import type * as values from "#values";

/** Purchase and set up a prepaid VPS in the selected data center. */
export type Order = {
    /** The catalog price item ID including the selected currency and prepaid term. */
    readonly price: string;
    readonly template: number;
    readonly paymentMethod?: number;
    readonly postInstallScript?: number;
};

export type VpsOptions = {
    /** The billing catalog item ID of the VPS plan. */
    readonly plan: string;
    /** Credential variable prefix for Hostinger. */
    readonly credential?: string;
    /** The VPS data center ID. Omit it to discover every VPS data center the account can see. Required with `order`. */
    readonly dataCenter?: number;
    readonly order?: Order;
};

/** A VPS plan in the Hostinger billing catalog. Without `order`, the plan prices the offering and creates nothing. */
export interface Vps extends values.Declared<"hostinger.vps"> {}

/** A VPS plan in the Hostinger billing catalog. Without `order`, the plan prices the offering and creates nothing. */
function vps(options: VpsOptions): Vps;
function vps(...stated: unknown[]): unknown {
    return build({"builder":"hostinger.vps","kind":"Capacity","tag":"hostinger.vps"}, stated);
}

export const hostinger = { vps };
