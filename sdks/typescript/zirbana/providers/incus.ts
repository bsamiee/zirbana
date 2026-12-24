// --- [DECLARATIONS] --------------------------------------------------------------------

import {written} from "#/values";

/** Virtual machine capacity in an Incus project. */
function machine(options: import("#/definition").IncusMachine): {
    readonly "incus.machine": import("#/definition").IncusMachine;
} {
    return written({ "incus.machine": { ...options } });
}

/**
 * Provision a virtual machine from an Incus image.
 *
 * @param image The image fingerprint or alias.
 */
function instance(image: string, options: Omit<import("#/definition").IncusLaunch, "image"> = {}): {
    readonly "incus.instance": import("#/definition").IncusLaunch;
} {
    return written({ "incus.instance": { ...options, image: image } });
}

export const incus: { readonly machine: typeof machine; readonly instance: typeof instance } = { machine, instance };
