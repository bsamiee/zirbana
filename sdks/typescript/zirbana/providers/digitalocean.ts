// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

// --- [DECLARATIONS] --------------------------------------------------------------------

import type * as definition from "#definition";
import { build } from "#values";
import type * as values from "#values";

/** Image and network of a Droplet to create. */
export type Launch = {
    /** An image slug or numeric ID in the region. */
    readonly image: string;
    readonly ipv6?: boolean;
    /** UUID of an existing subnet of `vpc`. Leave it out when a declared subnet lists this machine. */
    readonly subnet?: string;
    /** VPC UUID. Omit to use the regional default VPC. */
    readonly vpc?: string;
};

export type DropletOptions = {
    /** The size slug of the Droplet. */
    readonly size: string;
    /** Credential variable prefix for DigitalOcean. */
    readonly credential?: string;
    /** Image and network of the Droplet to create. */
    readonly launch?: Launch;
    /** A region slug. Omit it to discover the size in every offered region. Required with `launch`. */
    readonly region?: string;
};

/** A Droplet size and region. Without `launch`, the plan prices the offering and creates nothing. */
export interface Droplet extends values.Declared<"digitalocean.droplet"> {}

/** A Droplet size and region. Without `launch`, the plan prices the offering and creates nothing. */
function droplet(options: DropletOptions): Droplet;
function droplet(...stated: unknown[]): unknown {
    return build({"builder":"digitalocean.droplet","kind":"Capacity","tag":"digitalocean.droplet"}, stated);
}

export type PostgresOptions = {
    /** The DigitalOcean region slug. */
    readonly region: string;
    /** The database plan size slug. */
    readonly size: string;
    /** Who connects to the server beside the machines of the apps it serves: IPv4 ranges, and `runner` for the computer that applies. Omit to admit those machines alone. */
    readonly admits?: ReadonlyArray<definition.Admission>;
    readonly credential?: string;
};

/** DigitalOcean Managed PostgreSQL. Clusters take queues and streams from PostgreSQL 19. New ones require databases without extensions and schema files. */
export interface Postgres extends values.Declared<"digitalocean.postgres"> {}

/** DigitalOcean Managed PostgreSQL. Clusters take queues and streams from PostgreSQL 19. New ones require databases without extensions and schema files. */
function postgres(options: PostgresOptions): Postgres;
function postgres(...stated: unknown[]): unknown {
    return build({"builder":"digitalocean.postgres","kind":"HostedService","tag":"digitalocean.postgres"}, stated);
}

export type SpacesOptions = {
    /** Provider region for the bucket. */
    readonly region: string;
    /** Credential variable prefix for the provider account. */
    readonly credential?: string;
};

/** DigitalOcean Spaces for app object storage. Provisioning is unavailable. */
export interface Spaces extends values.Declared<"digitalocean.spaces"> {}

/** DigitalOcean Spaces for app object storage. Provisioning is unavailable. */
function spaces(options: SpacesOptions): Spaces;
function spaces(...stated: unknown[]): unknown {
    return build({"builder":"digitalocean.spaces","kind":"HostedService","tag":"digitalocean.spaces"}, stated);
}

export type VpcOptions = { readonly credential?: string };

/** DigitalOcean VPC network in one region. */
export interface Vpc extends values.Declared<"digitalocean.vpc"> {}

/** DigitalOcean VPC network in one region. */
function vpc(region: string, options?: VpcOptions): Vpc;
function vpc(...stated: unknown[]): unknown {
    return build({"arguments":["region"],"builder":"digitalocean.vpc","kind":"NetworkProvider","tag":"digitalocean.vpc"}, stated);
}

export type ZoneOptions = {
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

/** DigitalOcean DNS zone in the account selected by the credentials. */
export interface Zone extends values.Declared<"digitalocean.zone"> {}

/**
 * DigitalOcean DNS zone in the account selected by the credentials.
 *
 * @param domain Domain of the zone. The document writes it as `zone:<domain>`.
 */
function zone(domain: string, options?: ZoneOptions): Zone;
function zone(...stated: unknown[]): unknown {
    return build({"arguments":["id"],"builder":"digitalocean.zone","identity":["id","zone"],"kind":"Zone","tag":"digitalocean.zone"}, stated);
}

export const digitalocean = { droplet, postgres, spaces, vpc, zone };
