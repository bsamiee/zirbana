// --- [DECLARATIONS] --------------------------------------------------------------------

import {written} from "#/values";

/** A Droplet size and region. Without `image`, the plan prices the offering and creates nothing. */
export type DigitaloceanDroplet = {
    /** Credential variable prefix for DigitalOcean. */
    readonly credential?: string;
    /** An image slug or numeric ID in the region. */
    readonly image?: string;
    readonly ipv6?: boolean;
    /** A region slug. Omit it to discover the size in every offered region. Required with `image`. */
    readonly region?: string;
    /** The size slug of the Droplet. */
    readonly size: string;
    /** An existing subnet UUID. Omit when a declared subnet assigns this machine. */
    readonly subnet?: string;
    /** VPC UUID. Omit to use the regional default VPC. */
    readonly vpc?: string;
};

/** DigitalOcean Managed PostgreSQL. New clusters require databases without extensions, schema files, queues or streams. */
export type DigitaloceanPostgres = {
    readonly credential?: string;
    /** The DigitalOcean region slug. */
    readonly region: string;
    /** The database plan size slug. */
    readonly size: string;
};

export type DigitaloceanZone = {
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<import("#/definition").Address>;
    readonly credential?: string;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string;
    readonly id: `zone:${string}`;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
};

/** A Droplet size and region. Without `image`, the plan prices the offering and creates nothing. */
function droplet(options: DigitaloceanDroplet): {
    readonly "digitalocean.droplet": DigitaloceanDroplet;
} {
    return written("Capacity", { "digitalocean.droplet": { ...options } });
}

/** DigitalOcean Managed PostgreSQL. New clusters require databases without extensions, schema files, queues or streams. */
function postgres(options: DigitaloceanPostgres): {
    readonly "digitalocean.postgres": DigitaloceanPostgres;
} {
    return written("HostedService", { "digitalocean.postgres": { ...options } });
}

/** DigitalOcean Spaces for app object storage. Provisioning is unavailable. */
function spaces(options: import("#/definition").ObjectStorage): {
    readonly "digitalocean.spaces": import("#/definition").ObjectStorage;
} {
    return written("HostedService", { "digitalocean.spaces": { ...options } });
}

function vpc(region: string, options: {
    readonly credential?: string;
} = {}): {
    readonly "digitalocean.vpc": {
        readonly credential?: string;
        readonly region: string;
    };
} {
    return written("NetworkProvider", { "digitalocean.vpc": { ...options, region } });
}

/** DigitalOcean DNS zone in the account selected by the credentials. */
function zone(domain: string, options: Omit<DigitaloceanZone, "id"> = {}): {
    readonly "digitalocean.zone": DigitaloceanZone;
} {
    const id = `zone:${domain}` as const;
    return written("Zone", { "digitalocean.zone": { ...options, id } });
}

export const digitalocean: { readonly droplet: typeof droplet; readonly postgres: typeof postgres; readonly spaces: typeof spaces; readonly vpc: typeof vpc; readonly zone: typeof zone } = { droplet, postgres, spaces, vpc, zone };
