// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

// --- [DECLARATIONS] --------------------------------------------------------------------

import { build } from "#values";
import type * as values from "#values";

export type TailnetOptions = {
    readonly credential?: string;
    /** Tags with which machines join. The policy file of the tailnet has to name an owner for each. Without a tag, a machine belongs to the user of the credential, and its login expires. */
    readonly tags?: ReadonlyArray<string>;
};

/** Tailscale network, reached with the account that owns it. */
export interface Tailnet extends values.Declared<"tailscale.tailnet"> {}

/** Tailscale network, reached with the account that owns it. */
function tailnet(tailnet: string, options?: TailnetOptions): Tailnet;
function tailnet(...stated: unknown[]): unknown {
    return build({"arguments":["tailnet"],"builder":"tailscale.tailnet","kind":"Mesh","tag":"tailscale.tailnet"}, stated);
}

export const tailscale = { tailnet };
