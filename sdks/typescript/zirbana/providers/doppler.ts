// --- [DECLARATIONS] --------------------------------------------------------------------

import {build} from "#/values";

/** A Doppler project named for the backend with one config per environment. */
function project(): {
    readonly "doppler.project": Record<string, never>;
};
function project(...stated: unknown[]): unknown {
    return build({"builder":"doppler.project","kind":"HostedService","tag":"doppler.project"}, stated);
}

export const doppler: { readonly project: typeof project } = { project };
