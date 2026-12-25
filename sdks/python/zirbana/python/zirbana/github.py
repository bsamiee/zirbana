"""Builders of a definition, and the types they accept.

`zirbana-bindings` writes this file from the schema of the definition. Change a type or a description
where the schema declares it, and the form of this file in the generator's `python.rs`.
"""

from typing import TypedDict
from zirbana._values import Declaration, build
import zirbana

__all__ = ["Cron", "Delivery", "PreviewPolicy", "Repository", "delivery"]



type Cron = str
"""Cron expression of GitHub Actions in UTC: minute, hour, day, month and weekday, such as `30 5 * * MON-FRI`."""


class PreviewPolicy(TypedDict):
    environment: zirbana.Environment
    """Named environment to use as the preview template."""
    lifetime: zirbana.Duration
    """Maximum lifetime from pull request creation."""


type Repository = str
"""GitHub repository as `<owner>/<name>`."""


class Delivery(Declaration):
    """GitHub delivery settings. By default, use the Git repository's origin and default branch."""

    __slots__ = ()


def delivery(
    production: zirbana.Environment,
    /,
    *,
    branch: str | None = None,
    drift: Cron | None = None,
    preview: PreviewPolicy | None = None,
    repository: Repository | None = None,
    runner: str | None = None,
) -> Delivery:
    """GitHub delivery settings. By default, use the Git repository's origin and default branch.

    Args:
        production: Environment deployed when a revision reaches the production branch.
        branch: Production branch, using the repository's default when omitted.
        drift: Cron schedule for GitHub Actions to inspect drift and expire previews.
        preview: Preview deployments for open pull requests and their expiration policy.
        repository: Repository owned by the named GitHub user or organization.
        runner: GitHub Actions runner label for the workflow.
    """
    return build(
        Delivery,
        {
            "production": production,
            "branch": branch,
            "drift": drift,
            "preview": preview,
            "repository": repository,
            "runner": runner,
        },
        tag="github.delivery",
    )
