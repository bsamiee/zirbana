// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

// --- [DECLARATIONS] --------------------------------------------------------------------

import type * as definition from "#definition";
import { build } from "#values";
import type * as values from "#values";

export type Endpoint = { readonly unix: string } | { readonly https: string };

/** Image and network of an Incus VM to create. */
export type Launch = {
    /** The image fingerprint or alias. */
    readonly image: string;
    /** An existing Incus network. Omit to use the network of the profiles. */
    readonly network?: string;
    /** Incus profiles. Omit to use those of the image, or `default`. */
    readonly profiles?: ReadonlyArray<string>;
    /** Simple streams server that holds the image. Omit to use an image of the Incus server. */
    readonly remote?: string;
};

export type MachineOptions = {
    readonly endpoint: Endpoint;
    readonly project: string;
    readonly cpus?: number;
    readonly credential?: string;
    /** Image and network of the VM to create. */
    readonly launch?: Launch;
    /** Memory limit of the VM. */
    readonly memory?: definition.Size;
    /** Storage pool of the machine's independent disks. */
    readonly pool?: string;
};

/** Virtual machine in an Incus project. Without `launch`, the plan reads its capacity and creates nothing. */
export interface Machine extends values.Declared<"incus.machine"> {}

/** Virtual machine in an Incus project. Without `launch`, the plan reads its capacity and creates nothing. */
function machine(options: MachineOptions): Machine;
function machine(...stated: unknown[]): unknown {
    return build({"builder":"incus.machine","kind":"Capacity","tag":"incus.machine"}, stated);
}

export const incus = { machine };
