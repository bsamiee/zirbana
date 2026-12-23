// --- [DECLARATIONS] -------------------------------------------------------------------

import {written} from "../../kernel.ts";

function tailnet(tailnet: string, options: {
    readonly credential?: string | null;
} = {}): {
    readonly "tailscale.tailnet": {
        readonly credential?: string | null;
        readonly tailnet: string;
    };
} {
    return written({ "tailscale.tailnet": { ...options, tailnet: tailnet } });
}

export const tailscale: { readonly tailnet: typeof tailnet } = { tailnet };
