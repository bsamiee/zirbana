// --- [DECLARATIONS] --------------------------------------------------------------------

import {written} from "#/values";

/** Cloud SQL for PostgreSQL in a Google Cloud project and region. Provisioning is unavailable. */
export type GoogleCloudSql = {
    readonly credential?: string;
    /** The Google Cloud project ID. */
    readonly project: string;
    /** The Google Cloud region. */
    readonly region: string;
    /** The Cloud SQL instance tier. */
    readonly tier: string;
};

/** A Compute Engine instance in a Google Cloud project and zone. Without `image`, the plan prices the offering and creates nothing. */
export type GoogleCompute = {
    /** Credential variable prefix for Google Cloud. */
    readonly credential?: string;
    readonly externalIp?: boolean;
    /** The source image resource path for the boot disk. */
    readonly image?: string;
    /** The Compute Engine machine type name. */
    readonly machineType: string;
    /** An existing network resource path. Omit when a subnetwork identifies its network. */
    readonly network?: string;
    /** The Google Cloud project ID. */
    readonly project: string;
    readonly subnetwork?: string;
    /** The Compute Engine zone. */
    readonly zone: string;
};

/** Cloud DNS managed zone. State the managed zone name or ID in the project as `existing` or `adopt`. */
export type GoogleDnsZone = {
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<import("#/definition").Address>;
    readonly credential?: string;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string;
    /** Zone domain, serialized as `zone:<domain>`. */
    readonly id: `zone:${string}`;
    readonly project: string;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
};

/** Existing Google Cloud Storage bucket for remote state. */
export type GoogleStorage = {
    /** Globally unique bucket name. */
    readonly bucket: string;
    /** Credential variable prefix for Google Cloud. */
    readonly credential?: string;
};

/** A Compute Engine instance in a Google Cloud project and zone. Without `image`, the plan prices the offering and creates nothing. */
function compute(options: GoogleCompute): {
    readonly "google.compute": GoogleCompute;
} {
    return written("Capacity", { "google.compute": { ...options } });
}

/** Cloud SQL for PostgreSQL in a Google Cloud project and region. Provisioning is unavailable. */
function cloudSql(options: GoogleCloudSql): {
    readonly "google.cloudSql": GoogleCloudSql;
} {
    return written("HostedService", { "google.cloudSql": { ...options } });
}

function vpc(project: string, options: {
    readonly credential?: string;
} = {}): {
    readonly "google.vpc": {
        readonly credential?: string;
        readonly project: string;
    };
} {
    return written("NetworkProvider", { "google.vpc": { ...options, project } });
}

/**
 * Existing Google Cloud Storage bucket for remote state. State and backups on it are unavailable.
 *
 * @param bucket Globally unique bucket name.
 */
function storage(bucket: string, options: Omit<GoogleStorage, "bucket"> = {}): {
    readonly "google.storage": GoogleStorage;
} {
    return written("Store", { "google.storage": { ...options, bucket } });
}

/**
 * A Cloud DNS managed zone in its Google Cloud project.
 *
 * @param domain Zone domain, serialized as `zone:<domain>`.
 */
function dns(domain: string, options: Omit<GoogleDnsZone, "id">): {
    readonly "google.dns": GoogleDnsZone;
} {
    const id = `zone:${domain}` as const;
    return written("Zone", { "google.dns": { ...options, id } });
}

export const google: { readonly compute: typeof compute; readonly cloudSql: typeof cloudSql; readonly vpc: typeof vpc; readonly storage: typeof storage; readonly dns: typeof dns } = { compute, cloudSql, vpc, storage, dns };
