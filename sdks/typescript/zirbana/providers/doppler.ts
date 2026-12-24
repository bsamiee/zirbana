// --- [DECLARATIONS] --------------------------------------------------------------------

import {written} from "#/values";

/** A Doppler project named for the backend with one config per environment. */
function project(): {
    readonly "doppler.project": Record<string, never>;
} {
    return written("HostedService", { "doppler.project": {} });
}

export const doppler: { readonly project: typeof project } = { project };
