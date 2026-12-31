// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

// --- [DECLARATIONS] --------------------------------------------------------------------

import type * as definition from "#definition";
import { build } from "#values";
import type * as values from "#values";

/** An Azure image resource ID or a version of a platform image. */
export type Image = { readonly id: string } | {
    readonly marketplace: { readonly publisher: string; readonly offer: string; readonly sku: string; readonly version: string };
};

/** Image and network of a virtual machine to create. */
export type Launch = {
    readonly image: Image;
    /** The ARM resource ID of an existing network interface. Omit when a declared subnet assigns this machine. */
    readonly networkInterface?: string;
    /** Security type. Omit to let Azure choose Trusted Launch where image and size allow it. */
    readonly security?: Security;
};

/** Copies of an Azure share within its region. */
export type Redundancy = "zone" | "local";

/** `trusted-launch` starts with Secure Boot and a virtual TPM. `standard` has neither, for unsigned drivers and for machine images. */
export type Security = "standard" | "trusted-launch";

export type VirtualMachineOptions = {
    /** The Azure subscription ID. */
    readonly subscription: string;
    /** The Azure location name. */
    readonly region: string;
    /** The virtual machine SKU name. */
    readonly size: string;
    /** Credential variable prefix for Azure. */
    readonly credential?: string;
    /** Image and network of the virtual machine to create. */
    readonly launch?: Launch;
    /** Resource group for the machine and the objects created with it. Required with `launch`. */
    readonly resourceGroup?: string;
    /** A logical Availability Zone within the location. Omit it to discover the regional and zonal offerings. */
    readonly zone?: string;
};

/** An Azure virtual machine in a subscription and location. Without `launch`, the plan prices the offering and creates nothing. */
export interface VirtualMachine extends values.Declared<"azure.virtualMachine"> {}

/** An Azure virtual machine in a subscription and location. Without `launch`, the plan prices the offering and creates nothing. */
function virtualMachine(options: VirtualMachineOptions): VirtualMachine;
function virtualMachine(...stated: unknown[]): unknown {
    return build({"builder":"azure.virtualMachine","kind":"Capacity","tag":"azure.virtualMachine"}, stated);
}

export type FilesOptions = {
    /** The Azure subscription ID. */
    readonly subscription: string;
    /** The Azure location name. */
    readonly region: string;
    /** Resource group of the share. */
    readonly resourceGroup: string;
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string;
    /** Credential variable prefix for Azure. */
    readonly credential?: string;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string;
    /** Provisioned IOPS. Omit to use what Azure recommends for the size. */
    readonly iops?: number;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string;
    /** Where Azure keeps copies of the files. Defaults to `zone`. */
    readonly redundancy?: Redundancy;
    /** Capacity. Required for a new share. A larger size grows it. */
    readonly size?: definition.Size;
    /** The ARM resource ID of an existing subnet for the private endpoint of the share. Leave it out when a declared subnet lists the machines that mount it. */
    readonly subnet?: string;
    /** Provisioned throughput in MiB per second. Omit to use what Azure recommends for the size. */
    readonly throughput?: number;
};

/** Azure Files share with NFS in a subscription and location. */
export interface Files extends values.Declared<"azure.files"> {}

/** Azure Files share with NFS in a subscription and location. */
function files(options: FilesOptions): Files;
function files(...stated: unknown[]): unknown {
    return build({"builder":"azure.files","kind":"FilesystemSource","tag":"azure.files"}, stated);
}

export type FlexibleServerOptions = {
    /** The Azure subscription ID. */
    readonly subscription: string;
    /** The Azure location name. */
    readonly region: string;
    /** Resource group of the server. */
    readonly resourceGroup: string;
    /** The Flexible Server SKU tier. */
    readonly tier: string;
    /** The Flexible Server SKU name. */
    readonly size: string;
    /** Who connects to the server beside the machines of the apps it serves: IPv4 ranges, and `runner` for the computer that applies. Omit to admit those machines alone. */
    readonly admits?: ReadonlyArray<definition.Admission>;
    readonly credential?: string;
};

/** Azure Database for PostgreSQL Flexible Server. Servers take queues and streams from PostgreSQL 19. New ones require databases without extensions and schema files. */
export interface FlexibleServer extends values.Declared<"azure.flexibleServer"> {}

/** Azure Database for PostgreSQL Flexible Server. Servers take queues and streams from PostgreSQL 19. New ones require databases without extensions and schema files. */
function flexibleServer(options: FlexibleServerOptions): FlexibleServer;
function flexibleServer(...stated: unknown[]): unknown {
    return build({"builder":"azure.flexibleServer","kind":"HostedService","tag":"azure.flexibleServer"}, stated);
}

export type VirtualNetworkOptions = { readonly credential?: string };

/** Azure virtual network in one region of a resource group. */
export interface VirtualNetwork extends values.Declared<"azure.virtualNetwork"> {}

/** Azure virtual network in one region of a resource group. */
function virtualNetwork(subscription: string, resourceGroup: string, region: string, options?: VirtualNetworkOptions): VirtualNetwork;
function virtualNetwork(...stated: unknown[]): unknown {
    return build({"arguments":["subscription","resourceGroup","region"],"builder":"azure.virtualNetwork","kind":"NetworkProvider","tag":"azure.virtualNetwork"}, stated);
}

export type KeyVaultOptions = {
    /** Credential variable prefix. Omit to allow the machine's Azure identity. */
    readonly credential?: string;
    /** Version identifier. Omit to read the current version. */
    readonly version?: string;
};

/** An Azure Key Vault secret holding a JSON object of string values. */
export interface KeyVault extends values.Declared<"azure.keyVault"> {}

/** An Azure Key Vault secret holding a JSON object of string values. */
function keyVault(vault: string, secret: string, options?: KeyVaultOptions): KeyVault;
function keyVault(...stated: unknown[]): unknown {
    return build({"arguments":["vault","secret"],"builder":"azure.keyVault","kind":"SecretSource","tag":"azure.keyVault"}, stated);
}

export type BlobOptions = {
    /** Credential variable prefix for Azure. */
    readonly credential?: string;
};

/** Existing Azure Blob Storage container. */
export interface Blob extends values.Declared<"azure.blob"> {}

/**
 * Existing Azure Blob Storage container.
 *
 * @param account Storage account name.
 */
function blob(account: string, container: string, options?: BlobOptions): Blob;
function blob(...stated: unknown[]): unknown {
    return build({"arguments":["account","container"],"builder":"azure.blob","kind":"Store","tag":"azure.blob"}, stated);
}

export type DnsOptions = {
    readonly subscription: string;
    readonly resourceGroup: string;
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<definition.Address>;
    readonly credential?: string;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
};

/** A public Azure DNS zone in its subscription and resource group. */
export interface Dns extends values.Declared<"azure.dns"> {}

/**
 * A public Azure DNS zone in its subscription and resource group.
 *
 * @param domain Domain of the zone. The document writes it as `zone:<domain>`.
 */
function dns(domain: string, options: DnsOptions): Dns;
function dns(...stated: unknown[]): unknown {
    return build({"arguments":["id"],"builder":"azure.dns","identity":["id","zone"],"kind":"Zone","tag":"azure.dns"}, stated);
}

export const azure = { virtualMachine, files, flexibleServer, virtualNetwork, keyVault, blob, dns };
