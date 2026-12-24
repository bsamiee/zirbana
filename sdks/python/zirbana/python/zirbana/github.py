# --- [DECLARATIONS] ---------------------------------------------------------------------

from typing import NotRequired, TypedDict, cast
import zirbana
import zirbana._values

__all__ = ["Cron", "GitHubDelivery", "PreviewPolicy", "Repository", "delivery"]

type Cron = str
"""A five-field GitHub Actions cron expression."""

class GitHubDelivery(TypedDict):
    """GitHub delivery settings. By default, use the Git repository's origin and default branch."""

    branch: NotRequired[str]
    """Production branch, using the repository's default when omitted."""
    drift: NotRequired[Cron]
    """Cron schedule for GitHub Actions to inspect drift and expire previews."""
    preview: NotRequired[PreviewPolicy]
    """Preview deployments for open pull requests and their expiration policy."""
    production: zirbana.Environment
    """Environment deployed when a revision reaches the production branch."""
    repository: NotRequired[Repository]
    """Repository owned by the named GitHub user or organization."""
    runner: NotRequired[str]
    """GitHub Actions runner label for the workflow."""

class PreviewPolicy(TypedDict):
    environment: zirbana.Environment
    """Named environment to use as the preview template."""
    lifetime: zirbana.Duration
    """Maximum lifetime from pull request creation."""

class Repository(TypedDict):
    name: str
    owner: str

def delivery(production: zirbana.Environment, /, *, branch: str | None = None, drift: Cron | None = None, preview: PreviewPolicy | None = None, repository: Repository | None = None, runner: str | None = None) -> zirbana.DeliveryGithubDelivery:
    """GitHub delivery settings. By default, use the Git repository's origin and default branch.

    Args:
        production: Environment deployed when a revision reaches the production branch.
        branch: Production branch, using the repository's default when omitted.
        drift: Cron schedule for GitHub Actions to inspect drift and expire previews.
        preview: Preview deployments for open pull requests and their expiration policy.
        repository: Repository owned by the named GitHub user or organization.
        runner: GitHub Actions runner label for the workflow.
    """
    return cast(zirbana.DeliveryGithubDelivery, zirbana._values.build({"builder":"github.delivery","kind":"Delivery","tag":"github.delivery","arguments":["production"]}, {"production": production, "branch": branch, "drift": drift, "preview": preview, "repository": repository, "runner": runner}))
