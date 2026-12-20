# --- [DECLARATIONS] --------------------------------------------------------------------

from collections.abc import Sequence
from types import EllipsisType
from zirbana import _generated, _kernel

__all__ = ["instance", "machine"]

def machine(*, cpus: int | None | EllipsisType = ..., credential: str | None | EllipsisType = ..., endpoint: _generated.IncusEndpoint, memory_bytes: int | None | EllipsisType = ..., project: str) -> _generated.CapacityIncusMachine:
    return _kernel.written({"incus.machine": {**({"cpus": None if cpus is None else cpus} if not (isinstance(cpus, EllipsisType)) else {}), **({"credential": None if credential is None else credential} if not (isinstance(credential, EllipsisType)) else {}), "endpoint": endpoint, **({"memoryBytes": None if memory_bytes is None else memory_bytes} if not (isinstance(memory_bytes, EllipsisType)) else {}), "project": project}})

def instance(image: str, /, *, network: str | None | EllipsisType = ..., pool: str | None | EllipsisType = ..., private: bool | None | EllipsisType = ..., profiles: Sequence[str] | None = None, remote: str | None | EllipsisType = ..., user: _generated.UserName | None = None) -> _generated.ServerIncusInstance:
    return _kernel.written({"incus.instance": {"image": image, **({"network": None if network is None else network} if not (isinstance(network, EllipsisType)) else {}), **({"pool": None if pool is None else pool} if not (isinstance(pool, EllipsisType)) else {}), **({"private": None if private is None else private} if not (isinstance(private, EllipsisType)) else {}), **({"profiles": profiles} if not (profiles is None) else {}), **({"remote": None if remote is None else remote} if not (isinstance(remote, EllipsisType)) else {}), **({"user": user} if not (user is None) else {})}})
