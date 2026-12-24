// --- [DECLARATIONS] -------------------------------------------------------------------

import {named, written} from "#/values";

function compute(options: import("#/definition").GoogleCompute): {
    readonly "google.compute": import("#/definition").GoogleCompute;
} {
    return written({ "google.compute": { ...options } });
}

function cloudSql(options: import("#/definition").GoogleCloudSql): {
    readonly "google.cloudSql": import("#/definition").GoogleCloudSql;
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
function instance(image: string, user: import("#/definition").UserName, options: Omit<import("#/definition").GoogleLaunch, "image" | "user"> = {}): {
    readonly "google.instance": import("#/definition").GoogleLaunch;
} {
    return written({ "google.instance": { ...options, image: image, user: user } });
}

/**
 * A Cloud DNS managed zone in its Google Cloud project.
 *
 * @param domain Zone domain, serialized as `zone:<domain>`.
 */
function dns(domain: string, options: Omit<import("#/definition").GoogleDnsZone, "id">): {
    readonly "google.dns": import("#/definition").GoogleDnsZone;
} {
    return written({ "google.dns": { ...options, id: named("zone", domain, "google.dns", "domain") } });
}

export const google: { readonly compute: typeof compute; readonly cloudSql: typeof cloudSql; readonly vpc: typeof vpc; readonly instance: typeof instance; readonly dns: typeof dns } = { compute, cloudSql, vpc, instance, dns };
