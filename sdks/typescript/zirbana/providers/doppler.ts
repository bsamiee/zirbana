// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

// --- [DECLARATIONS] --------------------------------------------------------------------

import { build } from "#values";
import type * as values from "#values";

export type ProjectOptions = {
    /** Variable holding the Doppler token. Omit to read `DOPPLER_TOKEN`. */
    readonly token?: string;
};

/** Secret values of an existing Doppler project and config. */
export interface Project extends values.Declared<"doppler.project"> {}

/** Secret values of an existing Doppler project and config. */
function project(project: string, config: string, options?: ProjectOptions): Project;
function project(...stated: unknown[]): unknown {
    return build({"arguments":["project","config"],"builder":"doppler.project","kind":"SecretSource","tag":"doppler.project"}, stated);
}

export const doppler = { project };
