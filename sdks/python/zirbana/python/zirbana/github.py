# --- [DECLARATIONS] --------------------------------------------------------------------

from types import EllipsisType
from typing import TypedDict, cast
from zirbana import definition
import zirbana.values

__all__ = ["Delivery", "DeliveryGithubDelivery", "delivery"]

type Delivery = DeliveryGithubDelivery

type _DeliveryGithubDeliveryGithubDelivery = definition.GitHubDelivery
DeliveryGithubDelivery = TypedDict("DeliveryGithubDelivery", {"github.delivery": _DeliveryGithubDeliveryGithubDelivery})

def delivery(production: definition.Environment, /, *, branch: str | None | EllipsisType = ..., drift: definition.Cron5 | None | EllipsisType = ..., preview: definition.PreviewPolicy | None | EllipsisType = ..., repository: definition.Repository | None | EllipsisType = ..., runner: str | None | EllipsisType = ...) -> DeliveryGithubDelivery:
    return zirbana.values.written({"github.delivery": {"production": cast(definition.EnvironmentId, zirbana.values.refer(production, zirbana.values.Accepted(kinds=("environment",)), "github.delivery", "production")), **({"branch": branch} if not (isinstance(branch, EllipsisType)) else {}), **({"drift": drift} if not (isinstance(drift, EllipsisType)) else {}), **({"preview": preview} if not (isinstance(preview, EllipsisType)) else {}), **({"repository": repository} if not (isinstance(repository, EllipsisType)) else {}), **({"runner": runner} if not (isinstance(runner, EllipsisType)) else {})}})
