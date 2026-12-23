// --- [DECLARATIONS] -------------------------------------------------------------------

import {written} from "../../kernel.ts";

function machine(options: import("../zirbana.ts").IncusMachine): {
    readonly "incus.machine": import("../zirbana.ts").IncusMachine;
} {
    return written({ "incus.machine": { ...options } });
}

/** @param image The image fingerprint or alias. */
function instance(image: string, options: Omit<import("../zirbana.ts").IncusLaunch, "image"> = {}): {
    readonly "incus.instance": import("../zirbana.ts").IncusLaunch;
} {
    return written({ "incus.instance": { ...options, image: image } });
}

export const incus: { readonly machine: typeof machine; readonly instance: typeof instance } = { machine, instance };
