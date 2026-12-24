# --- [DECLARATIONS] ---------------------------------------------------------------------

from types import EllipsisType
from typing import TypedDict, cast
import zirbana
import zirbana._values

__all__ = ["Delivery", "DeliveryGithubDelivery", "delivery"]

type Delivery = DeliveryGithubDelivery

type _DeliveryGithubDeliveryGithubDelivery = zirbana.GitHubDelivery
DeliveryGithubDelivery = TypedDict("DeliveryGithubDelivery", {"github.delivery": _DeliveryGithubDeliveryGithubDelivery})

def delivery(production: zirbana.Environment, /, *, branch: str | None | EllipsisType = ..., drift: zirbana.Cron5 | None | EllipsisType = ..., preview: zirbana.PreviewPolicy | None | EllipsisType = ..., repository: zirbana.Repository | None | EllipsisType = ..., runner: str | None | EllipsisType = ...) -> DeliveryGithubDelivery:
    """GitHub delivery settings. By default, use the Git repository's origin and default branch.

    Args:
        production: Environment deployed when a revision reaches the production branch.
        branch: Production branch, using the repository's default when omitted.
        drift: Cron schedule for GitHub Actions to inspect drift and expire previews.
        preview: Preview deployments for open pull requests and their expiration policy.
        repository: Repository owned by the named GitHub user or organization.
        runner: GitHub Actions runner label for the workflow.
    """
    return zirbana._values.written({"github.delivery": {"production": cast(zirbana.EnvironmentId, zirbana._values.refer(production, zirbana._values.Accepted(kinds=("environment",)), "github.delivery", "production")), **({"branch": branch} if not (isinstance(branch, EllipsisType)) else {}), **({"drift": drift} if not (isinstance(drift, EllipsisType)) else {}), **({"preview": preview} if not (isinstance(preview, EllipsisType)) else {}), **({"repository": repository} if not (isinstance(repository, EllipsisType)) else {}), **({"runner": runner} if not (isinstance(runner, EllipsisType)) else {})}})
