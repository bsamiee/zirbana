# --- [DECLARATIONS] --------------------------------------------------------------------

from collections.abc import Sequence
from types import EllipsisType
from zirbana import definition
import zirbana.values

__all__ = ["instance", "machine"]

def machine(*, cpus: int | None | EllipsisType = ..., credential: str | None | EllipsisType = ..., endpoint: definition.IncusEndpoint, memory_bytes: int | None | EllipsisType = ..., project: str) -> definition.CapacityIncusMachine:
    return zirbana.values.written({"incus.machine": {**({"cpus": cpus} if not (isinstance(cpus, EllipsisType)) else {}), **({"credential": credential} if not (isinstance(credential, EllipsisType)) else {}), "endpoint": endpoint, **({"memoryBytes": memory_bytes} if not (isinstance(memory_bytes, EllipsisType)) else {}), "project": project}})

def instance(image: str, /, *, network: str | None | EllipsisType = ..., pool: str | None | EllipsisType = ..., private: bool | None | EllipsisType = ..., profiles: Sequence[str] | None = None, remote: definition.Endpoint | None | EllipsisType = ..., user: definition.UserName | None = None) -> definition.ServerIncusInstance:
    return zirbana.values.written({"incus.instance": {"image": image, **({"network": network} if not (isinstance(network, EllipsisType)) else {}), **({"pool": pool} if not (isinstance(pool, EllipsisType)) else {}), **({"private": private} if not (isinstance(private, EllipsisType)) else {}), **({"profiles": profiles} if not (profiles is None) else {}), **({"remote": remote} if not (isinstance(remote, EllipsisType)) else {}), **({"user": user} if not (user is None) else {})}})
