// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

// --- [DECLARATIONS] --------------------------------------------------------------------

import type * as definition from "#definition";
import { build } from "#values";
import type * as values from "#values";

/** Image and network of a Compute Engine instance to create. */
export type Launch = {
    /** The source image resource path for the boot disk. */
    readonly image: string;
    /** Assign a public IPv4 address. */
    readonly externalIp?: boolean;
    /** An existing network resource path. Omit when a subnetwork identifies its network. */
    readonly network?: string;
    /** An existing subnetwork resource path. Leave it out when a declared subnet lists this machine. */
    readonly subnetwork?: string;
};

/** Region or zone that keeps the files of a Filestore instance. */
export type Location = { readonly region: string } | { readonly zone: string };

export type ComputeOptions = {
    /** The Google Cloud project ID. */
    readonly project: string;
    /** The Compute Engine zone. */
    readonly zone: string;
    /** The Compute Engine machine type name. */
    readonly machineType: string;
    /** Credential variable prefix for Google Cloud. */
    readonly credential?: string;
    /** Image and network of the instance to create. */
    readonly launch?: Launch;
};

/** A Compute Engine instance in a Google Cloud project and zone. Without `launch`, the plan prices the offering and creates nothing. */
export interface Compute extends values.Declared<"google.compute"> {}

/** A Compute Engine instance in a Google Cloud project and zone. Without `launch`, the plan prices the offering and creates nothing. */
function compute(options: ComputeOptions): Compute;
function compute(...stated: unknown[]): unknown {
    return build({"builder":"google.compute","kind":"Capacity","tag":"google.compute"}, stated);
}

export type FilestoreOptions = {
    /** The Google Cloud project ID. */
    readonly project: string;
    /** Region or zone that keeps the files. */
    readonly location: Location;
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string;
    /** Credential variable prefix for Google Cloud. */
    readonly credential?: string;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string;
    /** Provisioned IOPS, for a tier and size that take them. Omit to let the size decide. */
    readonly iops?: number;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string;
    /** An existing network resource path to mount the instance from. Leave it out when a declared network holds the machines that mount it. */
    readonly network?: string;
    /** Name of an allocated address range for private services access. Omit to peer the instance with the network directly. */
    readonly reservedRange?: string;
    /** Capacity. Required for a new instance. A larger size grows it. */
    readonly size?: definition.Size;
    /** Service tier as Google names it, such as `ENTERPRISE`. Omit for the regional tier in a region and the zonal one in a zone. */
    readonly tier?: string;
};

/** Filestore instance in a Google Cloud project. */
export interface Filestore extends values.Declared<"google.filestore"> {}

/** Filestore instance in a Google Cloud project. */
function filestore(options: FilestoreOptions): Filestore;
function filestore(...stated: unknown[]): unknown {
    return build({"builder":"google.filestore","kind":"FilesystemSource","tag":"google.filestore"}, stated);
}

export type CloudSqlOptions = {
    /** The Google Cloud project ID. */
    readonly project: string;
    /** The Google Cloud region. */
    readonly region: string;
    /** The Cloud SQL instance tier. */
    readonly tier: string;
    /** Who connects to the server beside the machines of the apps it serves: IPv4 ranges, and `runner` for the computer that applies. Omit to admit those machines alone. */
    readonly admits?: ReadonlyArray<definition.Admission>;
    readonly credential?: string;
};

/** Cloud SQL for PostgreSQL in a Google Cloud project and region. Servers take queues and streams from PostgreSQL 19. New ones require databases without extensions and schema files. */
export interface CloudSql extends values.Declared<"google.cloudSql"> {}

/** Cloud SQL for PostgreSQL in a Google Cloud project and region. Servers take queues and streams from PostgreSQL 19. New ones require databases without extensions and schema files. */
function cloudSql(options: CloudSqlOptions): CloudSql;
function cloudSql(...stated: unknown[]): unknown {
    return build({"builder":"google.cloudSql","kind":"HostedService","tag":"google.cloudSql"}, stated);
}

export type VpcOptions = { readonly credential?: string };

/** Google Cloud VPC network of a project. Each of its subnets states a region. */
export interface Vpc extends values.Declared<"google.vpc"> {}

/** Google Cloud VPC network of a project. Each of its subnets states a region. */
function vpc(project: string, options?: VpcOptions): Vpc;
function vpc(...stated: unknown[]): unknown {
    return build({"arguments":["project"],"builder":"google.vpc","kind":"NetworkProvider","tag":"google.vpc"}, stated);
}

export type SecretManagerOptions = {
    /** Credential variable prefix. Omit to allow Google Application Default Credentials. */
    readonly credential?: string;
    /** API endpoint for a regional secret. Omit to use the global endpoint. */
    readonly endpoint?: string;
    /** Version number or alias. Omit to read latest. */
    readonly version?: string;
};

/** A Google Secret Manager version holding a JSON object of string values. */
export interface SecretManager extends values.Declared<"google.secretManager"> {}

/**
 * A Google Secret Manager version holding a JSON object of string values.
 *
 * @param secret Full secret resource name, such as projects/my-project/secrets/application.
 */
function secretManager(secret: string, options?: SecretManagerOptions): SecretManager;
function secretManager(...stated: unknown[]): unknown {
    return build({"arguments":["secret"],"builder":"google.secretManager","kind":"SecretSource","tag":"google.secretManager"}, stated);
}

export type StorageOptions = {
    /** Credential variable prefix for the bucket's account. */
    readonly credential?: string;
};

/** Existing Google Cloud Storage bucket. */
export interface Storage extends values.Declared<"google.storage"> {}

/**
 * Existing Google Cloud Storage bucket.
 *
 * @param bucket Provider-assigned bucket name.
 */
function storage(bucket: string, options?: StorageOptions): Storage;
function storage(...stated: unknown[]): unknown {
    return build({"arguments":["bucket"],"builder":"google.storage","kind":"Store","tag":"google.storage"}, stated);
}

export type DnsOptions = {
    readonly project: string;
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

/** Cloud DNS public managed zone in its Google Cloud project. State its name or ID as `existing` or `adopt` when the project holds several zones of the domain. */
export interface Dns extends values.Declared<"google.dns"> {}

/**
 * Cloud DNS public managed zone in its Google Cloud project. State its name or ID as `existing` or `adopt` when the project holds several zones of the domain.
 *
 * @param domain Domain of the zone. The document writes it as `zone:<domain>`.
 */
function dns(domain: string, options: DnsOptions): Dns;
function dns(...stated: unknown[]): unknown {
    return build({"arguments":["id"],"builder":"google.dns","identity":["id","zone"],"kind":"Zone","tag":"google.dns"}, stated);
}

export const google = { compute, filestore, cloudSql, vpc, secretManager, storage, dns };
