// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

// --- [DECLARATIONS] --------------------------------------------------------------------

import { build } from "#values";
import type * as values from "#values";

export type B2Options = {
    /** Credential variable prefix for the bucket's account. */
    readonly credential?: string;
};

/** Existing Backblaze B2 bucket for backups. The bucket region comes from the account credentials. */
export interface B2 extends values.Declared<"backblaze.b2"> {}

/**
 * Existing Backblaze B2 bucket for backups. The bucket region comes from the account credentials.
 *
 * @param bucket Provider-assigned bucket name.
 */
function b2(bucket: string, options?: B2Options): B2;
function b2(...stated: unknown[]): unknown {
    return build({"arguments":["bucket"],"builder":"backblaze.b2","kind":"Store","tag":"backblaze.b2"}, stated);
}

export const backblaze = { b2 };
