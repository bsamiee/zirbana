// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

// --- [DECLARATIONS] --------------------------------------------------------------------

import type * as definition from "#definition";
import { build } from "#values";
import type * as values from "#values";

export type NetworkOptions = {
    /** Largest packet inside the network in bytes. The default passes every usual path. State `1420` where all machines reach each other with packets of 1500 bytes, and up to `8921` in a network with jumbo frames. */
    readonly mtu?: number;
    /** UDP port at which machines reach each other. `apply` opens it in the networks it creates, and on machines with `upkeep.firewall` for the others alone. */
    readonly port?: number;
    /** Private IPv4 range that numbers the machines, such as `10.77.0.0/24`. By default, the engine picks one that no machine and no declared network uses, and keeps it. */
    readonly range?: definition.Ipv4Net;
    /** Machine that forwards between two others when neither has an address that the other reaches. It can read what it forwards. */
    readonly relay?: definition.Machine;
};

/** WireGuard network between the machines themselves, without an account. Each machine makes its private key and keeps it. */
export interface Network extends values.Declared<"wireguard.network"> {}

/** WireGuard network between the machines themselves, without an account. Each machine makes its private key and keeps it. */
function network(options?: NetworkOptions): Network;
function network(...stated: unknown[]): unknown {
    return build({"builder":"wireguard.network","kind":"Mesh","tag":"wireguard.network"}, stated);
}

export const wireguard = { network };
