// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

// --- [DECLARATIONS] --------------------------------------------------------------------

import type * as definition from "#definition";
import * as values from "#values";

export type ProjectOptions = {
    /** Variable holding the Doppler token. Omit to read `DOPPLER_TOKEN`. */
    readonly token?: string;
};

/** Secret values of an existing Doppler project and config. */
function project(project: string, config: string, options?: ProjectOptions): definition.SecretSource;
function project(...stated: unknown[]): unknown {
    return values.build({"arguments":["project","config"],"builder":"doppler.project","kind":"SecretSource","tag":"doppler.project"}, stated);
}

export const doppler = { project };
