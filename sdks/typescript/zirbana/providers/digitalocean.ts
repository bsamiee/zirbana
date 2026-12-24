// --- [DECLARATIONS] --------------------------------------------------------------------

import {named, written} from "#/values";

/** DigitalOcean Droplet size and optional region. */
function server(options: import("#/definition").DigitaloceanServer): {
    readonly "digitalocean.server": import("#/definition").DigitaloceanServer;
} {
    return written({ "digitalocean.server": { ...options } });
}

/** DigitalOcean Managed PostgreSQL. New clusters require databases without extensions, schema files, queues or streams. */
function postgres(options: import("#/definition").DigitaloceanPostgres): {
    readonly "digitalocean.postgres": import("#/definition").DigitaloceanPostgres;
} {
    return written({ "digitalocean.postgres": { ...options } });
}

/** DigitalOcean Spaces for app object storage. Provisioning is unavailable. */
function spaces(options: import("#/definition").ObjectStorage): {
    readonly "digitalocean.spaces": import("#/definition").ObjectStorage;
} {
    return written({ "digitalocean.spaces": { ...options } });
}

function vpc(region: string, options: {
    readonly credential?: string | null;
    readonly existing?: string | null;
} = {}): {
    readonly "digitalocean.vpc": {
        readonly credential?: string | null;
        readonly existing?: string | null;
        readonly region: string;
    };
} {
    return written({ "digitalocean.vpc": { ...options, region: region } });
}

/** @param image An image slug or numeric ID in the declared region. */
function droplet(image: string, options: {
    readonly ipv6?: boolean;
    /** An existing subnet UUID. Omit when a declared subnet assigns this machine. */
    readonly subnet?: string | null;
    /** VPC UUID. Omit to use the regional default VPC. */
    readonly vpc?: string | null;
} = {}): {
    readonly "digitalocean.droplet": {
        /** An image slug or numeric ID in the declared region. */
        readonly image: string;
        readonly ipv6?: boolean;
        /** An existing subnet UUID. Omit when a declared subnet assigns this machine. */
        readonly subnet?: string | null;
        /** VPC UUID. Omit to use the regional default VPC. */
        readonly vpc?: string | null;
    };
} {
    return written({ "digitalocean.droplet": { ...options, image: image } });
}

/** DigitalOcean DNS zone in the account selected by the credentials. */
function zone(domain: string, options: Omit<import("#/definition").DigitaloceanZone, "id"> = {}): {
    readonly "digitalocean.zone": import("#/definition").DigitaloceanZone;
} {
    return written({ "digitalocean.zone": { ...options, id: named("zone", domain, "digitalocean.zone", "domain") } });
}

export const digitalocean: { readonly server: typeof server; readonly postgres: typeof postgres; readonly spaces: typeof spaces; readonly vpc: typeof vpc; readonly droplet: typeof droplet; readonly zone: typeof zone } = { server, postgres, spaces, vpc, droplet, zone };
