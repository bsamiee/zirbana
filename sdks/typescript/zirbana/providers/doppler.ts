// --- [DECLARATIONS] --------------------------------------------------------------------

/** A Doppler project named for the backend with one config per environment. */
function project(): "doppler.project" {
    return "doppler.project";
}

export const doppler: { readonly project: typeof project } = { project };
