// --- [DECLARATIONS] -------------------------------------------------------------------

import {named, written} from "../../kernel.ts";

function compute(options: import("../zirbana.ts").GoogleCompute): {
    readonly "google.compute": import("../zirbana.ts").GoogleCompute;
} {
    return written({ "google.compute": { ...options } });
}

function cloudSql(options: import("../zirbana.ts").GoogleCloudSql): {
    readonly "google.cloudSql": import("../zirbana.ts").GoogleCloudSql;
} {
    return written({ "google.cloudSql": { ...options } });
}

/**
 * A Cloud DNS managed zone in its Google Cloud project.
 *
 * @param domain The identity of the zone, including its domain.
 */
function dns(domain: string, options: Omit<import("../zirbana.ts").GoogleDnsZone, "id">): {
    readonly "google.dns": import("../zirbana.ts").GoogleDnsZone;
} {
    return written({ "google.dns": { ...options, id: named("zone", domain, "google.dns", "domain") } });
}

export const google: { readonly compute: typeof compute; readonly cloudSql: typeof cloudSql; readonly dns: typeof dns } = { compute, cloudSql, dns };
