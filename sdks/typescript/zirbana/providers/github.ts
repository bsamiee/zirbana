// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

// --- [DECLARATIONS] --------------------------------------------------------------------

import type * as definition from "#definition";
import { build } from "#values";
import type * as values from "#values";

/** Cron expression of GitHub Actions in UTC: minute, hour, day, month and weekday, such as `30 5 * * MON-FRI`. */
export type Cron = string;

export type EngineRelease = {
    /** GitHub repository that publishes the engine release. */
    readonly repository: Repository;
    /** Exact engine version, without the release tag's `v` prefix. */
    readonly version: string;
    /** GitHub Actions run ID with the private installation artifact. Omit to download the tagged release assets. */
    readonly run?: number;
};

export type PreviewPolicy = {
    /** Named environment to use as the preview template. */
    readonly environment: definition.Environment;
    /** Maximum lifetime from pull request creation. */
    readonly lifetime: definition.Duration;
    /** Application secret source for previews. Keys are scoped to each preview's environment name. */
    readonly applicationSecrets?: definition.SecretSource;
    /** Environment whose newest sanitized archive a new preview starts from. Omit to start with the schema and seeds. */
    readonly data?: definition.Environment;
    /** Run the schedules of processes and queues in previews that start from `data`. Defaults to `false`, so no preview repeats what the original does by the clock. */
    readonly schedules?: boolean;
};

/** GitHub repository as `<owner>/<name>`. */
export type Repository = string;

export type DeliveryOptions = {
    /** Production branch, using the repository's default when omitted. */
    readonly branch?: string;
    /** Cron schedule for GitHub Actions to inspect drift and expire previews. */
    readonly drift?: Cron;
    /** Engine release to install. By default, install the release of the engine that generated the workflow. */
    readonly engine?: EngineRelease;
    /** Preview deployments for open pull requests and their expiration policy. */
    readonly preview?: PreviewPolicy;
    /** Repository owned by the named GitHub user or organization. */
    readonly repository?: Repository;
    /** GitHub Actions runner label for the workflow. */
    readonly runner?: string;
};

/** GitHub delivery settings. By default, use the Git repository's origin and default branch. */
export interface Delivery extends values.Declared<"github.delivery"> {}

/**
 * GitHub delivery settings. By default, use the Git repository's origin and default branch.
 *
 * @param production Environment deployed when a revision reaches the production branch.
 */
function delivery(production: definition.Environment, options?: DeliveryOptions): Delivery;
function delivery(...stated: unknown[]): unknown {
    return build({"arguments":["production"],"builder":"github.delivery","kind":"Delivery","tag":"github.delivery"}, stated);
}

export const github = { delivery };
