# --- [DECLARATIONS] ---------------------------------------------------------------------

from collections.abc import MutableSequence
from types import EllipsisType
import zirbana
import zirbana._values

__all__ = ["instance", "machine"]

def machine(*, cpus: int | None | EllipsisType = ..., credential: str | None | EllipsisType = ..., endpoint: zirbana.IncusEndpoint, memory_bytes: int | None | EllipsisType = ..., project: str) -> zirbana.CapacityIncusMachine:
    """Virtual machine capacity in an Incus project.

    Args:
        memory_bytes: VM memory limit in bytes.
    """
    return zirbana._values.written({"incus.machine": {**({"cpus": cpus} if not (isinstance(cpus, EllipsisType)) else {}), **({"credential": credential} if not (isinstance(credential, EllipsisType)) else {}), "endpoint": endpoint, **({"memoryBytes": memory_bytes} if not (isinstance(memory_bytes, EllipsisType)) else {}), "project": project}})

def instance(image: str, /, *, network: str | None | EllipsisType = ..., pool: str | None | EllipsisType = ..., private: bool | None | EllipsisType = ..., profiles: MutableSequence[str] | tuple[str, ...] | None = None, remote: zirbana.Endpoint | None | EllipsisType = ..., user: zirbana.UserName | None = None) -> zirbana.ServerIncusInstance:
    """Provision a virtual machine from an Incus image.

    Args:
        image: The image fingerprint or alias.
        private: Use the guest's private address. Omit for the usual Incus private network.
    """
    return zirbana._values.written({"incus.instance": {"image": image, **({"network": network} if not (isinstance(network, EllipsisType)) else {}), **({"pool": pool} if not (isinstance(pool, EllipsisType)) else {}), **({"private": private} if not (isinstance(private, EllipsisType)) else {}), **({"profiles": profiles} if not (profiles is None) else {}), **({"remote": remote} if not (isinstance(remote, EllipsisType)) else {}), **({"user": user} if not (user is None) else {})}})
