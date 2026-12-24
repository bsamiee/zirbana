// --- [DECLARATIONS] --------------------------------------------------------------------

import {build} from "#/values";

export type IncusEndpoint = {
    readonly unix: string;
} | {
    readonly https: string;
};

/** Virtual machine in an Incus project. Without `image`, the plan reads its capacity and creates nothing. */
export type IncusMachine = {
    readonly cpus?: number;
    readonly credential?: string;
    readonly endpoint: IncusEndpoint;
    /** The image fingerprint or alias. */
    readonly image?: string;
    /** VM memory limit in bytes. */
    readonly memoryBytes?: number;
    readonly network?: string;
    readonly pool?: string;
    readonly profiles?: ReadonlyArray<string>;
    readonly project: string;
    readonly remote?: string;
};

/** Virtual machine in an Incus project. Without `image`, the plan reads its capacity and creates nothing. */
function machine(options: IncusMachine): {
    readonly "incus.machine": IncusMachine;
};
function machine(...stated: unknown[]): unknown {
    return build({"builder":"incus.machine","kind":"Capacity","tag":"incus.machine"}, stated);
}

export const incus: { readonly machine: typeof machine } = { machine };
