# --- [DECLARATIONS] --------------------------------------------------------------------

from types import EllipsisType
from typing import TypedDict, cast
from zirbana import _generated, _kernel

__all__ = ["Delivery", "DeliveryGithubDelivery", "delivery"]

type Delivery = DeliveryGithubDelivery

type _DeliveryGithubDeliveryGithubDelivery = _generated.GitHubDelivery
DeliveryGithubDelivery = TypedDict("DeliveryGithubDelivery", {"github.delivery": _DeliveryGithubDeliveryGithubDelivery})

def delivery(production: _generated.Environment, /, *, branch: str | None | EllipsisType = ..., drift: str | None | EllipsisType = ..., preview: _generated.PreviewPolicy | None | EllipsisType = ..., repository: _generated.Repository | None | EllipsisType = ..., runner: str | None | EllipsisType = ...) -> DeliveryGithubDelivery:
    return _kernel.written({"github.delivery": {"production": cast(_generated.EnvironmentId, _kernel.refer(production, _kernel.Accepted(kinds=("environment",)), "github.delivery", "production")), **({"branch": None if branch is None else branch} if not (isinstance(branch, EllipsisType)) else {}), **({"drift": None if drift is None else drift} if not (isinstance(drift, EllipsisType)) else {}), **({"preview": None if preview is None else preview} if not (isinstance(preview, EllipsisType)) else {}), **({"repository": None if repository is None else repository} if not (isinstance(repository, EllipsisType)) else {}), **({"runner": None if runner is None else runner} if not (isinstance(runner, EllipsisType)) else {})}})
