// --- [DECLARATIONS] --------------------------------------------------------------------

import {build} from "#/values";

/** A five-field GitHub Actions cron expression. */
export type Cron = string;

/** GitHub delivery settings. By default, use the Git repository's origin and default branch. */
export type Delivery = {
    /** Production branch, using the repository's default when omitted. */
    readonly branch?: string;
    /** Cron schedule for GitHub Actions to inspect drift and expire previews. */
    readonly drift?: Cron;
    /** Preview deployments for open pull requests and their expiration policy. */
    readonly preview?: PreviewPolicy;
    /** Environment deployed when a revision reaches the production branch. */
    readonly production: import("#/definition").Environment;
    /** Repository owned by the named GitHub user or organization. */
    readonly repository?: Repository;
    /** GitHub Actions runner label for the workflow. */
    readonly runner?: string;
};

export type PreviewPolicy = {
    /** Named environment to use as the preview template. */
    readonly environment: import("#/definition").Environment;
    /** Maximum lifetime from pull request creation. */
    readonly lifetime: import("#/definition").Duration;
};

/** GitHub repository as `<owner>/<name>`. */
export type Repository = string;

/**
 * GitHub delivery settings. By default, use the Git repository's origin and default branch.
 *
 * @param production Environment deployed when a revision reaches the production branch.
 */
function delivery(production: import("#/definition").Environment, options?: Omit<Delivery, "production">): {
    readonly "github.delivery": Delivery;
};
function delivery(...stated: unknown[]): unknown {
    return build({"builder":"github.delivery","kind":"Delivery","tag":"github.delivery","arguments":["production"]}, stated);
}

export const github: { readonly delivery: typeof delivery } = { delivery };
