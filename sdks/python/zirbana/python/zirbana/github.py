"""Builders of a definition, and the types they accept.

`zirbana-bindings` writes this file from the schema of the definition. Change a type or a description
where the schema declares it, and the form of this file in the generator's `python.rs`.
"""

from zirbana import _values
lazy import zirbana
lazy from zirbana._lists import ListOf
lazy from collections.abc import Mapping
lazy from string.templatelib import Template
lazy from typing import Any, Literal, NotRequired, overload, TypedDict

__all__ = ["Cron", "Delivery", "EngineRelease", "PreviewPolicy", "Repository", "delivery"]


type Cron = str
"""Cron expression of GitHub Actions in UTC: minute, hour, day, month and weekday, such as `30 5 * * MON-FRI`."""


class EngineRelease(TypedDict, closed=True):
    repository: Repository
    """GitHub repository that publishes the engine release."""
    version: str
    """Exact engine version, without the release tag's `v` prefix."""
    run: NotRequired[int]
    """GitHub Actions run ID with the private installation artifact. Omit to download the tagged release assets."""


class PreviewPolicy(TypedDict, closed=True):
    environment: zirbana.Environment
    """Named environment to use as the preview template."""
    lifetime: zirbana.Duration
    """Maximum lifetime from pull request creation."""
    applicationSecrets: NotRequired[zirbana.SecretSource]
    """Application secret source for previews. Keys are scoped to each preview's environment name."""
    data: NotRequired[zirbana.Environment]
    """Environment whose newest sanitized archive a new preview starts from. Omit to start with the schema and seeds."""
    schedules: NotRequired[bool]
    """Run the schedules of processes and queues in previews that start from `data`. Defaults to `False`, so no preview repeats what the original does by the clock."""


type Repository = str
"""GitHub repository as `<owner>/<name>`."""


class Delivery(_values.Declaration):
    """GitHub delivery settings. By default, use the Git repository's origin and default branch."""

    __slots__ = ()


def delivery(
    production: zirbana.Environment,
    /,
    *,
    branch: str | None = None,
    drift: Cron | None = None,
    engine: EngineRelease | None = None,
    preview: PreviewPolicy | None = None,
    repository: Repository | None = None,
    runner: str | None = None,
) -> Delivery:
    """GitHub delivery settings. By default, use the Git repository's origin and default branch.

    Args:
        production: Environment deployed when a revision reaches the production branch.
        branch: Production branch, using the repository's default when omitted.
        drift: Cron schedule for GitHub Actions to inspect drift and expire previews.
        engine: Engine release to install. By default, install the release of the engine that generated the workflow.
        preview: Preview deployments for open pull requests and their expiration policy.
        repository: Repository owned by the named GitHub user or organization.
        runner: GitHub Actions runner label for the workflow.
    """
    return _values.build(
        Delivery,
        {
            "production": production,
            "branch": branch,
            "drift": drift,
            "engine": engine,
            "preview": preview,
            "repository": repository,
            "runner": runner,
        },
        tag="github.delivery",
    )
