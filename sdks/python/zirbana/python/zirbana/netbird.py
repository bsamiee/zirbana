"""Builders of a definition, and the types they accept.

`zirbana-bindings` writes this file from the schema of the definition. Change a type or a description
where the schema declares it, and the form of this file in the generator's `python.rs`.
"""

from zirbana._values import Declaration, build
lazy from zirbana._lists import ListOf

__all__ = ["Network", "network"]


class Network(Declaration):
    """NetBird network, hosted or on your own server."""

    __slots__ = ()


def network(endpoint: str, /, *, credential: str | None = None, groups: ListOf[str] | None = None) -> Network:
    """NetBird network, hosted or on your own server.

    Args:
        endpoint: Management API root over HTTPS, including its API path. Hosted and self-managed endpoints use the same contract.
        groups: Names of the groups that machines join. Policies of the network admit these groups.
    """
    return build(Network, {"endpoint": endpoint, "credential": credential, "groups": groups}, tag="netbird.network")
