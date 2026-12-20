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

function vpc(project: string, options: {
    readonly credential?: string | null;
    readonly existing?: string | null;
} = {}): {
    readonly "google.vpc": {
        readonly credential?: string | null;
        readonly existing?: string | null;
        readonly project: string;
    };
} {
    return written({ "google.vpc": { ...options, project: project } });
}

/**
 * @param image The source image resource path for the boot disk.
 * @param user The SSH user enrolled through instance metadata.
 */
function instance(image: string, user: import("../zirbana.ts").UserName, options: Omit<import("../zirbana.ts").GoogleLaunch, "image" | "user"> = {}): {
    readonly "google.instance": import("../zirbana.ts").GoogleLaunch;
} {
    return written({ "google.instance": { ...options, image: image, user: user } });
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

export const google: { readonly compute: typeof compute; readonly cloudSql: typeof cloudSql; readonly vpc: typeof vpc; readonly instance: typeof instance; readonly dns: typeof dns } = { compute, cloudSql, vpc, instance, dns };
