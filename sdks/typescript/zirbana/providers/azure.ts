// --- [DECLARATIONS] --------------------------------------------------------------------

import {named, written} from "#/values";

/** An Azure virtual machine size in a subscription and location. */
function virtualMachine(options: import("#/definition").AzureVirtualMachine): {
    readonly "azure.virtualMachine": import("#/definition").AzureVirtualMachine;
} {
    return written({ "azure.virtualMachine": { ...options } });
}

/** Azure Database for PostgreSQL Flexible Server. Provisioning is unavailable. */
function flexibleServer(options: import("#/definition").AzureFlexibleServer): {
    readonly "azure.flexibleServer": import("#/definition").AzureFlexibleServer;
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
 * Provision a virtual machine with a caller-selected image.
 *
 * @param user Administrator username required by Azure for the VM.
 */
function vm(resourceGroup: string, image: import("#/definition").AzureVmImage, user: import("#/definition").UserName, options: Omit<import("#/definition").AzureLaunch, "resourceGroup" | "image" | "user"> = {}): {
    readonly "azure.vm": import("#/definition").AzureLaunch;
} {
    return written({ "azure.vm": { ...options, resourceGroup: resourceGroup, image: image, user: user } });
}

/**
 * A public Azure DNS zone in its subscription and resource group.
 *
 * @param domain Zone domain, serialized as `zone:<domain>`.
 */
function dns(domain: string, options: Omit<import("#/definition").AzureDnsZone, "id">): {
    readonly "azure.dns": import("#/definition").AzureDnsZone;
} {
    return written({ "azure.dns": { ...options, id: named("zone", domain, "azure.dns", "domain") } });
}

export const azure: { readonly virtualMachine: typeof virtualMachine; readonly flexibleServer: typeof flexibleServer; readonly virtualNetwork: typeof virtualNetwork; readonly vm: typeof vm; readonly dns: typeof dns } = { virtualMachine, flexibleServer, virtualNetwork, vm, dns };
