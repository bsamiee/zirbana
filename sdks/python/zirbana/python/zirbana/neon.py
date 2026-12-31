"""Builders of a definition, and the types they accept.

`zirbana-bindings` writes this file from the schema of the definition. Change a type or a description
where the schema declares it, and the form of this file in the generator's `python.rs`.
"""

from zirbana import _values
lazy import zirbana
lazy from zirbana._lists import ListOf
lazy from collections.abc import Mapping
lazy from string.templatelib import Template
lazy from typing import Any, Literal, NotRequired, overload, TypedDict

__all__ = ["Autoscaling", "Postgres", "SuspendTimeout", "postgres"]


class Autoscaling(TypedDict, closed=True):
    """Smallest and largest compute of a Neon server."""

    min: zirbana.ComputeUnits
    max: zirbana.ComputeUnits


type SuspendTimeout = Literal["never"] | zirbana.Duration
"""Time such as `5m`, or `never` for compute that always runs."""


class Postgres(_values.Declaration):
    """PostgreSQL in a Neon project of its own. Its compute follows the load and suspends while nobody uses it. New servers run PostgreSQL 18 unless the instance states `major`, take queues and streams from PostgreSQL 19, and require databases without schema files. A database with queues or streams keeps its compute running."""

    __slots__ = ()


def postgres(
    *,
    region: str,
    size: Autoscaling,
    admits: ListOf[zirbana.Admission] | None = None,
    credential: str | None = None,
    organization: str | None = None,
    suspend_timeout: SuspendTimeout | None = None,
) -> Postgres:
    """PostgreSQL in a Neon project of its own. Its compute follows the load and suspends while nobody uses it. New servers run PostgreSQL 18 unless the instance states `major`, take queues and streams from PostgreSQL 19, and require databases without schema files. A database with queues or streams keeps its compute running.

    Args:
        region: The Neon region ID, such as `aws-eu-central-1`.
        size: Range of compute units that the server scales within. Equal limits keep one size.
        admits: Who connects to the server beside the machines of the apps it serves: IPv4 ranges, and `runner` for the computer that applies. An empty list admits those machines alone. Requires a Neon plan with IP Allow. Omit to accept every address, with the password and TLS as protection.
        credential: Credential variable prefix for Neon.
        organization: Neon organization ID. Omit it when the API key reaches exactly one organization.
        suspend_timeout: Time without use after which compute suspends, or `never`. The next connection starts it again. Omit to leave the setting of the server as it is, which for a new one is the default of your Neon plan.
    """
    return _values.build(
        Postgres,
        {
            "region": region,
            "size": size,
            "admits": admits,
            "credential": credential,
            "organization": organization,
            "suspendTimeout": suspend_timeout,
        },
        tag="neon.postgres",
    )
