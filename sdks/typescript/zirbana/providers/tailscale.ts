// --- [DECLARATIONS] --------------------------------------------------------------------

import {written} from "#/values";

function tailnet(tailnet: string, options: {
    readonly credential?: string;
} = {}): {
    readonly "tailscale.tailnet": {
        readonly credential?: string;
        readonly tailnet: string;
    };
} {
    return written("Mesh", { "tailscale.tailnet": { ...options, tailnet } });
}

export const tailscale: { readonly tailnet: typeof tailnet } = { tailnet };
