// --- [DECLARATIONS] -------------------------------------------------------------------

import {named, written} from "../values.ts";

function virtualMachine(options: import("../definition.ts").AzureVirtualMachine): {
    readonly "azure.virtualMachine": import("../definition.ts").AzureVirtualMachine;
} {
    return written({ "azure.virtualMachine": { ...options } });
}

function flexibleServer(options: import("../definition.ts").AzureFlexibleServer): {
    readonly "azure.flexibleServer": import("../definition.ts").AzureFlexibleServer;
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
function vm(resourceGroup: string, image: import("../definition.ts").AzureVmImage, networkInterface: string, user: import("../definition.ts").UserName, options: Omit<import("../definition.ts").AzureLaunch, "resourceGroup" | "image" | "networkInterface" | "user"> = {}): {
    readonly "azure.vm": import("../definition.ts").AzureLaunch;
} {
    return written({ "azure.vm": { ...options, resourceGroup: resourceGroup, image: image, networkInterface: networkInterface, user: user } });
}

/**
 * A public Azure DNS zone in its subscription and resource group.
 *
 * @param domain The identity of the zone, including its domain.
 */
function dns(domain: string, options: Omit<import("../definition.ts").AzureDnsZone, "id">): {
    readonly "azure.dns": import("../definition.ts").AzureDnsZone;
} {
    return written({ "azure.dns": { ...options, id: named("zone", domain, "azure.dns", "domain") } });
}

export const azure: { readonly virtualMachine: typeof virtualMachine; readonly flexibleServer: typeof flexibleServer; readonly virtualNetwork: typeof virtualNetwork; readonly vm: typeof vm; readonly dns: typeof dns } = { virtualMachine, flexibleServer, virtualNetwork, vm, dns };
