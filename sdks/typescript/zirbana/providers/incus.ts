// --- [DECLARATIONS] -------------------------------------------------------------------

import {written} from "../values.ts";

function machine(options: import("../definition.ts").IncusMachine): {
    readonly "incus.machine": import("../definition.ts").IncusMachine;
} {
    return written({ "incus.machine": { ...options } });
}

/** @param image The image fingerprint or alias. */
function instance(image: string, options: Omit<import("../definition.ts").IncusLaunch, "image"> = {}): {
    readonly "incus.instance": import("../definition.ts").IncusLaunch;
} {
    return written({ "incus.instance": { ...options, image: image } });
}

export const incus: { readonly machine: typeof machine; readonly instance: typeof instance } = { machine, instance };
