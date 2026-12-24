// --- [DECLARATIONS] --------------------------------------------------------------------

import {written} from "#/values";

/** Existing Azure Blob Storage container for remote state. */
export type AzureBlob = {
    /** Storage account name. */
    readonly account: string;
    readonly container: string;
    /** Credential variable prefix for Azure. */
    readonly credential?: string;
};

export type AzureDnsZone = {
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<import("#/definition").Address>;
    readonly credential?: string;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string;
    /** Zone domain, serialized as `zone:<domain>`. */
    readonly id: `zone:${string}`;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    readonly resourceGroup: string;
    readonly subscription: string;
};

/** Azure Database for PostgreSQL Flexible Server. Provisioning is unavailable. */
export type AzureFlexibleServer = {
    readonly credential?: string;
    /** The Azure location name. */
    readonly region: string;
    /** The Flexible Server SKU name. */
    readonly size: string;
    /** The Azure subscription ID. */
    readonly subscription: string;
    /** The Flexible Server SKU tier. */
    readonly tier: string;
};

/** An Azure virtual machine in a subscription and location. Without `image`, the plan prices the offering and creates nothing. */
export type AzureVirtualMachine = {
    /** Credential variable prefix for Azure. */
    readonly credential?: string;
    readonly image?: AzureVmImage;
    /** The ARM resource ID of an existing network interface. Omit it to create one in the machine's network. */
    readonly networkInterface?: string;
    /** The Azure location name. */
    readonly region: string;
    /** Resource group for the machine and the objects created with it. Required with `image`. */
    readonly resourceGroup?: string;
    /** The virtual machine SKU name. */
    readonly size: string;
    /** The Azure subscription ID. */
    readonly subscription: string;
    /** A logical Availability Zone within the location. Omit it to discover the regional and zonal offerings. */
    readonly zone?: string;
};

/** An Azure image resource ID or a version of a platform image. */
export type AzureVmImage = {
    readonly id: string;
} | {
    readonly marketplace: {
        readonly offer: string;
        readonly publisher: string;
        readonly sku: string;
        readonly version: string;
    };
};

/** An Azure virtual machine in a subscription and location. Without `image`, the plan prices the offering and creates nothing. */
function virtualMachine(options: AzureVirtualMachine): {
    readonly "azure.virtualMachine": AzureVirtualMachine;
} {
    return written("Capacity", { "azure.virtualMachine": { ...options } });
}

/** Azure Database for PostgreSQL Flexible Server. Provisioning is unavailable. */
function flexibleServer(options: AzureFlexibleServer): {
    readonly "azure.flexibleServer": AzureFlexibleServer;
} {
    return written("HostedService", { "azure.flexibleServer": { ...options } });
}

function virtualNetwork(subscription: string, resourceGroup: string, region: string, options: {
    readonly credential?: string;
} = {}): {
    readonly "azure.virtualNetwork": {
        readonly credential?: string;
        readonly region: string;
        readonly resourceGroup: string;
        readonly subscription: string;
    };
} {
    return written("NetworkProvider", { "azure.virtualNetwork": { ...options, subscription, resourceGroup, region } });
}

/**
 * Existing Azure Blob Storage container for remote state. State and backups on it are unavailable.
 *
 * @param account Storage account name.
 */
function blob(account: string, container: string, options: Omit<AzureBlob, "account" | "container"> = {}): {
    readonly "azure.blob": AzureBlob;
} {
    return written("Store", { "azure.blob": { ...options, account, container } });
}

/**
 * A public Azure DNS zone in its subscription and resource group.
 *
 * @param domain Zone domain, serialized as `zone:<domain>`.
 */
function dns(domain: string, options: Omit<AzureDnsZone, "id">): {
    readonly "azure.dns": AzureDnsZone;
} {
    const id = `zone:${domain}` as const;
    return written("Zone", { "azure.dns": { ...options, id } });
}

export const azure: { readonly virtualMachine: typeof virtualMachine; readonly flexibleServer: typeof flexibleServer; readonly virtualNetwork: typeof virtualNetwork; readonly blob: typeof blob; readonly dns: typeof dns } = { virtualMachine, flexibleServer, virtualNetwork, blob, dns };
