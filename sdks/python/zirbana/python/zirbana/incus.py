"""Builders of a definition, and the types they accept.

`zirbana-bindings` writes this file from the schema of the definition. Change a type or a description
where the schema declares it, and the form of this file in the generator's `python.rs`.
"""

from zirbana._values import Declaration, build
lazy import zirbana
lazy from zirbana._lists import ListOf
lazy from typing import NotRequired, TypedDict

__all__ = ["Endpoint", "EndpointHttps", "EndpointUnix", "Launch", "Machine", "machine"]


type Endpoint = EndpointUnix | EndpointHttps


class EndpointHttps(TypedDict, closed=True):
    https: str


class EndpointUnix(TypedDict, closed=True):
    unix: str


class Launch(TypedDict, closed=True):
    """Image and network of an Incus VM to create."""

    image: str
    """The image fingerprint or alias."""
    network: NotRequired[str]
    """An existing Incus network. Omit to use the network of the profiles."""
    profiles: NotRequired[ListOf[str]]
    """Incus profiles. Omit to use those of the image, or `default`."""
    remote: NotRequired[str]
    """Simple streams server that holds the image. Omit to use an image of the Incus server."""


class Machine(Declaration):
    """Virtual machine in an Incus project. Without `launch`, the plan reads its capacity and creates nothing."""

    __slots__ = ()


def machine(
    *,
    endpoint: Endpoint,
    project: str,
    cpus: int | None = None,
    credential: str | None = None,
    launch: Launch | None = None,
    memory: zirbana.Size | None = None,
    pool: str | None = None,
) -> Machine:
    """Virtual machine in an Incus project. Without `launch`, the plan reads its capacity and creates nothing.

    Args:
        launch: Image and network of the VM to create.
        memory: Memory limit of the VM.
        pool: Storage pool of the machine's independent disks.
    """
    return build(
        Machine,
        {
            "endpoint": endpoint,
            "project": project,
            "cpus": cpus,
            "credential": credential,
            "launch": launch,
            "memory": memory,
            "pool": pool,
        },
        tag="incus.machine",
    )
