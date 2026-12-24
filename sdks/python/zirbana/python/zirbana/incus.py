# --- [DECLARATIONS] ---------------------------------------------------------------------

from collections.abc import MutableSequence
from typing import NotRequired, TypedDict, cast
import zirbana
import zirbana._values

__all__ = ["IncusEndpoint", "IncusEndpointHttps", "IncusEndpointUnix", "IncusMachine", "machine"]

type IncusEndpoint = IncusEndpointUnix | IncusEndpointHttps

class IncusEndpointUnix(TypedDict):
    unix: str

class IncusEndpointHttps(TypedDict):
    https: str

class IncusMachine(TypedDict):
    """Virtual machine in an Incus project. Without `image`, the plan reads its capacity and creates nothing."""

    cpus: NotRequired[int]
    credential: NotRequired[str]
    endpoint: IncusEndpoint
    image: NotRequired[str]
    """The image fingerprint or alias."""
    memoryBytes: NotRequired[int]
    """VM memory limit in bytes."""
    network: NotRequired[str]
    pool: NotRequired[str]
    profiles: NotRequired[MutableSequence[str] | tuple[str, ...]]
    project: str
    remote: NotRequired[str]

def machine(*, cpus: int | None = None, credential: str | None = None, endpoint: IncusEndpoint, image: str | None = None, memory_bytes: int | None = None, network: str | None = None, pool: str | None = None, profiles: MutableSequence[str] | tuple[str, ...] | None = None, project: str, remote: str | None = None) -> zirbana.CapacityIncusMachine:
    """Virtual machine in an Incus project. Without `image`, the plan reads its capacity and creates nothing.

    Args:
        image: The image fingerprint or alias.
        memory_bytes: VM memory limit in bytes.
    """
    return cast(zirbana.CapacityIncusMachine, zirbana._values.build({"builder":"incus.machine","kind":"Capacity","tag":"incus.machine"}, {"cpus": cpus, "credential": credential, "endpoint": endpoint, "image": image, "memoryBytes": memory_bytes, "network": network, "pool": pool, "profiles": profiles, "project": project, "remote": remote}))
