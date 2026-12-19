// --- [DECLARATIONS] -------------------------------------------------------------------

import {written} from "../../kernel.ts";

function vps(options: import("../zirbana.ts").HostingerVps): {
    readonly "hostinger.vps": import("../zirbana.ts").HostingerVps;
} {
    return written({ "hostinger.vps": { ...options } });
}

export const hostinger: { readonly vps: typeof vps } = { vps };
