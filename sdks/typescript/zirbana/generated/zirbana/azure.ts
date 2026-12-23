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

function virtualNetwork(subscription: string, resourceGroup: string, region: string, options: {
    readonly credential?: string | null;
    readonly existing?: string | null;
} = {}): {
    readonly "azure.virtualNetwork": {
        readonly credential?: string | null;
        readonly existing?: string | null;
        readonly region: string;
        readonly resourceGroup: string;
        readonly subscription: string;
    };
} {
    return written({ "azure.virtualNetwork": { ...options, subscription: subscription, resourceGroup: resourceGroup, region: region } });
}

/**
 * @param networkInterface The ARM resource ID of an existing network interface.
 * @param user Administrator username required by Azure for the VM.
 */
function vm(resourceGroup: string, image: import("../zirbana.ts").AzureVmImage, networkInterface: string, user: import("../zirbana.ts").UserName, options: Omit<import("../zirbana.ts").AzureLaunch, "resourceGroup" | "image" | "networkInterface" | "user"> = {}): {
    readonly "azure.vm": import("../zirbana.ts").AzureLaunch;
} {
    return written({ "azure.vm": { ...options, resourceGroup: resourceGroup, image: image, networkInterface: networkInterface, user: user } });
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

export const azure: { readonly virtualMachine: typeof virtualMachine; readonly flexibleServer: typeof flexibleServer; readonly virtualNetwork: typeof virtualNetwork; readonly vm: typeof vm; readonly dns: typeof dns } = { virtualMachine, flexibleServer, virtualNetwork, vm, dns };
