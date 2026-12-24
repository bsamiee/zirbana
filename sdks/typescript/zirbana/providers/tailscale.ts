// --- [DECLARATIONS] --------------------------------------------------------------------

import {build} from "#/values";

function tailnet(tailnet: string, options?: {
    readonly credential?: string;
}): {
    readonly "tailscale.tailnet": {
        readonly credential?: string;
        readonly tailnet: string;
    };
};
function tailnet(...stated: unknown[]): unknown {
    return build({"builder":"tailscale.tailnet","kind":"Mesh","tag":"tailscale.tailnet","arguments":["tailnet"]}, stated);
}

export const tailscale: { readonly tailnet: typeof tailnet } = { tailnet };
