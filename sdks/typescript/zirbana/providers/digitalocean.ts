// --- [DECLARATIONS] -------------------------------------------------------------------

import {named, written} from "../values.ts";

/** A Droplet DigitalOcean rents, by its size and an optional region. */
function server(options: import("../definition.ts").DigitaloceanServer): {
    readonly "digitalocean.server": import("../definition.ts").DigitaloceanServer;
} {
    return written({ "digitalocean.server": { ...options } });
}

function postgres(options: import("../definition.ts").DigitaloceanPostgres): {
    readonly "digitalocean.postgres": import("../definition.ts").DigitaloceanPostgres;
} {
    return written({ "digitalocean.postgres": { ...options } });
}

/** DigitalOcean Spaces for app object storage in a DigitalOcean region. */
function spaces(options: import("../definition.ts").ObjectStorage): {
    readonly "digitalocean.spaces": import("../definition.ts").ObjectStorage;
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

/** A DNS domain in the DigitalOcean account authorized by the credential. */
function zone(domain: string, options: Omit<import("../definition.ts").DigitaloceanZone, "id"> = {}): {
    readonly "digitalocean.zone": import("../definition.ts").DigitaloceanZone;
} {
    return written({ "digitalocean.zone": { ...options, id: named("zone", domain, "digitalocean.zone", "domain") } });
}

export const digitalocean: { readonly server: typeof server; readonly postgres: typeof postgres; readonly spaces: typeof spaces; readonly vpc: typeof vpc; readonly droplet: typeof droplet; readonly zone: typeof zone } = { server, postgres, spaces, vpc, droplet, zone };
