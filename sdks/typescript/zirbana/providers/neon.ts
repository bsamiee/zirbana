// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

// --- [DECLARATIONS] --------------------------------------------------------------------

import type * as definition from "#definition";
import { build } from "#values";
import type * as values from "#values";

/** Smallest and largest compute of a Neon server. */
export type Autoscaling = { readonly min: definition.ComputeUnits; readonly max: definition.ComputeUnits };

/** Time such as `5m`, or `never` for compute that always runs. */
export type SuspendTimeout = "never" | (definition.Duration & Record<never, never>);

export type PostgresOptions = {
    /** The Neon region ID, such as `aws-eu-central-1`. */
    readonly region: string;
    /** Range of compute units that the server scales within. Equal limits keep one size. */
    readonly size: Autoscaling;
    /** Who connects to the server beside the machines of the apps it serves: IPv4 ranges, and `runner` for the computer that applies. An empty list admits those machines alone. Requires a Neon plan with IP Allow. Omit to accept every address, with the password and TLS as protection. */
    readonly admits?: ReadonlyArray<definition.Admission>;
    /** Credential variable prefix for Neon. */
    readonly credential?: string;
    /** Neon organization ID. Omit it when the API key reaches exactly one organization. */
    readonly organization?: string;
    /** Time without use after which compute suspends, or `never`. The next connection starts it again. Omit to leave the setting of the server as it is, which for a new one is the default of your Neon plan. */
    readonly suspendTimeout?: SuspendTimeout;
};

/** PostgreSQL in a Neon project of its own. Its compute follows the load and suspends while nobody uses it. New servers run PostgreSQL 18 unless the instance states `major`, take queues and streams from PostgreSQL 19, and require databases without schema files. A database with queues or streams keeps its compute running. */
export interface Postgres extends values.Declared<"neon.postgres"> {}

/** PostgreSQL in a Neon project of its own. Its compute follows the load and suspends while nobody uses it. New servers run PostgreSQL 18 unless the instance states `major`, take queues and streams from PostgreSQL 19, and require databases without schema files. A database with queues or streams keeps its compute running. */
function postgres(options: PostgresOptions): Postgres;
function postgres(...stated: unknown[]): unknown {
    return build({"builder":"neon.postgres","kind":"HostedService","tag":"neon.postgres"}, stated);
}

export const neon = { postgres };
