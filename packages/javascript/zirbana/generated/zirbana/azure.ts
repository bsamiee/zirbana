// --- [DECLARATIONS] -------------------------------------------------------------------

import {named, written} from "../../kernel.ts";

function virtualMachine(options: import("../zirbana.ts").AzureVirtualMachine): {
    readonly "azure.virtualMachine": import("../zirbana.ts").AzureVirtualMachine;
} {
    return written({ "azure.virtualMachine": { ...options } });
}

function flexibleServer(options: import("../zirbana.ts").AzureFlexibleServer): {
    readonly "azure.flexibleServer": import("../zirbana.ts").AzureFlexibleServer;
} {
    return written({ "azure.flexibleServer": { ...options } });
}

/**
 * A public Azure DNS zone in its subscription and resource group.
 *
 * @param domain The identity of the zone, including its domain.
 */
function dns(domain: string, options: Omit<import("../zirbana.ts").AzureDnsZone, "id">): {
    readonly "azure.dns": import("../zirbana.ts").AzureDnsZone;
} {
    return written({ "azure.dns": { ...options, id: named("zone", domain, "azure.dns", "domain") } });
}

export const azure: { readonly virtualMachine: typeof virtualMachine; readonly flexibleServer: typeof flexibleServer; readonly dns: typeof dns } = { virtualMachine, flexibleServer, dns };
