// --- [DECLARATIONS] -------------------------------------------------------------------

import {written} from "../../kernel.ts";

function tailnet(tailnet: string): {
    readonly "tailscale.tailnet": {
        readonly tailnet: string;
    };
} {
    return written({ "tailscale.tailnet": { tailnet: tailnet } });
}

export const tailscale: { readonly tailnet: typeof tailnet } = { tailnet };
