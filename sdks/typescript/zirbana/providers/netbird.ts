// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

// --- [DECLARATIONS] --------------------------------------------------------------------

import { build } from "#values";
import type * as values from "#values";

export type NetworkOptions = {
    readonly credential?: string;
    /** Names of the groups that machines join. Policies of the network admit these groups. */
    readonly groups?: ReadonlyArray<string>;
};

/** NetBird network, hosted or on your own server. */
export interface Network extends values.Declared<"netbird.network"> {}

/**
 * NetBird network, hosted or on your own server.
 *
 * @param endpoint Management API root over HTTPS, including its API path. Hosted and self-managed endpoints use the same contract.
 */
function network(endpoint: string, options?: NetworkOptions): Network;
function network(...stated: unknown[]): unknown {
    return build({"arguments":["endpoint"],"builder":"netbird.network","kind":"Mesh","tag":"netbird.network"}, stated);
}

export const netbird = { network };
