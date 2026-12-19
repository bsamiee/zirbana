// --- [DECLARATIONS] -------------------------------------------------------------------

import {named, written} from "../../kernel.ts";

/** A Droplet DigitalOcean rents, by its size and an optional region. */
function server(options: import("../zirbana.ts").DigitaloceanServer): {
    readonly "digitalocean.server": import("../zirbana.ts").DigitaloceanServer;
} {
    return written({ "digitalocean.server": { ...options } });
}

function postgres(options: import("../zirbana.ts").DigitaloceanPostgres): {
    readonly "digitalocean.postgres": import("../zirbana.ts").DigitaloceanPostgres;
} {
    return written({ "digitalocean.postgres": { ...options } });
}

function spaces(options: import("../zirbana.ts").DigitaloceanSpaces): {
    readonly "digitalocean.spaces": import("../zirbana.ts").DigitaloceanSpaces;
} {
    return written({ "digitalocean.spaces": { ...options } });
}

/** @param image An image slug or numeric ID in the declared region. */
function droplet(image: string, options: {
    readonly ipv6?: boolean;
    /** VPC UUID. Omit to use the regional default VPC. */
    readonly vpc?: string | null;
} = {}): {
    readonly "digitalocean.droplet": {
        /** An image slug or numeric ID in the declared region. */
        readonly image: string;
        readonly ipv6?: boolean;
        /** VPC UUID. Omit to use the regional default VPC. */
        readonly vpc?: string | null;
    };
} {
    return written({ "digitalocean.droplet": { ...options, image: image } });
}

/**
 * A DNS domain in the DigitalOcean account authorized by the credential.
 *
 * @param domain The identity of the zone, including its domain.
 */
function zone(domain: string): {
    readonly "digitalocean.zone": import("../zirbana.ts").DomainZone;
} {
    return written({ "digitalocean.zone": { id: named("zone", domain, "digitalocean.zone", "domain") } });
}

export const digitalocean: { readonly server: typeof server; readonly postgres: typeof postgres; readonly spaces: typeof spaces; readonly droplet: typeof droplet; readonly zone: typeof zone } = { server, postgres, spaces, droplet, zone };
