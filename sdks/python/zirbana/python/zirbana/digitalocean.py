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

__all__ = ["Droplet", "Launch", "Postgres", "Spaces", "Vpc", "Zone", "droplet", "postgres", "spaces", "vpc", "zone"]


class Launch(TypedDict, closed=True):
    """Image and network of a Droplet to create."""

    image: str
    """An image slug or numeric ID in the region."""
    ipv6: NotRequired[bool]
    subnet: NotRequired[str]
    """UUID of an existing subnet of `vpc`. Leave it out when a declared subnet lists this machine."""
    vpc: NotRequired[str]
    """VPC UUID. Omit to use the regional default VPC."""


class Droplet(_values.Declaration):
    """A Droplet size and region. Without `launch`, the plan prices the offering and creates nothing."""

    __slots__ = ()


def droplet(
    *,
    size: str,
    credential: str | None = None,
    launch: Launch | None = None,
    region: str | None = None,
) -> Droplet:
    """A Droplet size and region. Without `launch`, the plan prices the offering and creates nothing.

    Args:
        size: The size slug of the Droplet.
        credential: Credential variable prefix for DigitalOcean.
        launch: Image and network of the Droplet to create.
        region: A region slug. Omit it to discover the size in every offered region. Required with `launch`.
    """
    return _values.build(
        Droplet,
        {"size": size, "credential": credential, "launch": launch, "region": region},
        tag="digitalocean.droplet",
    )


class Postgres(_values.Declaration):
    """DigitalOcean Managed PostgreSQL. Clusters take queues and streams from PostgreSQL 19. New ones require databases without extensions and schema files."""

    __slots__ = ()


def postgres(
    *,
    region: str,
    size: str,
    admits: ListOf[zirbana.Admission] | None = None,
    credential: str | None = None,
) -> Postgres:
    """DigitalOcean Managed PostgreSQL. Clusters take queues and streams from PostgreSQL 19. New ones require databases without extensions and schema files.

    Args:
        region: The DigitalOcean region slug.
        size: The database plan size slug.
        admits: Who connects to the server beside the machines of the apps it serves: IPv4 ranges, and `runner` for the computer that applies. Omit to admit those machines alone.
    """
    return _values.build(
        Postgres,
        {"region": region, "size": size, "admits": admits, "credential": credential},
        tag="digitalocean.postgres",
    )


class Spaces(_values.Declaration):
    """DigitalOcean Spaces for app object storage. Provisioning is unavailable."""

    __slots__ = ()


def spaces(*, region: str, credential: str | None = None) -> Spaces:
    """DigitalOcean Spaces for app object storage. Provisioning is unavailable.

    Args:
        region: Provider region for the bucket.
        credential: Credential variable prefix for the provider account.
    """
    return _values.build(Spaces, {"region": region, "credential": credential}, tag="digitalocean.spaces")


class Vpc(_values.Declaration):
    """DigitalOcean VPC network in one region."""

    __slots__ = ()


def vpc(region: str, /, *, credential: str | None = None) -> Vpc:
    """DigitalOcean VPC network in one region."""
    return _values.build(Vpc, {"region": region, "credential": credential}, tag="digitalocean.vpc")


class Zone(_values.Declaration):
    """DigitalOcean DNS zone in the account selected by the credentials."""

    __slots__ = ()


def zone(
    domain: str,
    /,
    *,
    adopt: str | None = None,
    aliases: ListOf[zirbana.Address] | None = None,
    credential: str | None = None,
    existing: str | None = None,
    mark: str | None = None,
    protect: bool | None = None,
) -> Zone:
    """DigitalOcean DNS zone in the account selected by the credentials.

    Args:
        domain: Domain of the zone. The document writes it as `zone:<domain>`.
        adopt: Native ID of an existing object to take over. The engine then manages it as one it created.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        mark: UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
    """
    return _values.build(
        Zone,
        {
            "id": f"zone:{domain}",
            "adopt": adopt,
            "aliases": aliases,
            "credential": credential,
            "existing": existing,
            "mark": mark,
            "protect": protect,
        },
        tag="digitalocean.zone",
    )
