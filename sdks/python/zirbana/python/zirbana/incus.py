"""Builders of a definition, and the types they accept.

`zirbana-bindings` writes this file from the schema of the definition. Change a type or a description
where the schema declares it, and the form of this file in the generator's `python.rs`.
"""

from typing import TypedDict
from zirbana._values import Declaration, build

lazy from zirbana._lists import ListOf

__all__ = ["Endpoint", "EndpointHttps", "EndpointUnix", "Machine", "machine"]



type Endpoint = EndpointUnix | EndpointHttps


class EndpointHttps(TypedDict):
    https: str


class EndpointUnix(TypedDict):
    unix: str


class Machine(Declaration):
    """Virtual machine in an Incus project. Without `image`, the plan reads its capacity and creates nothing."""

    __slots__ = ()


def machine(
    *,
    endpoint: Endpoint,
    project: str,
    cpus: int | None = None,
    credential: str | None = None,
    image: str | None = None,
    memory_bytes: int | None = None,
    network: str | None = None,
    pool: str | None = None,
    profiles: ListOf[str] | None = None,
    remote: str | None = None,
) -> Machine:
    """Virtual machine in an Incus project. Without `image`, the plan reads its capacity and creates nothing.

    Args:
        image: The image fingerprint or alias.
        memory_bytes: VM memory limit in bytes.
    """
    return build(
        Machine,
        {
            "endpoint": endpoint,
            "project": project,
            "cpus": cpus,
            "credential": credential,
            "image": image,
            "memoryBytes": memory_bytes,
            "network": network,
            "pool": pool,
            "profiles": profiles,
            "remote": remote,
        },
        tag="incus.machine",
    )
