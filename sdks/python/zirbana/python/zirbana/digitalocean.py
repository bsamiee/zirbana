"""Builders of a definition, and the types they accept.

`zirbana-bindings` writes this file from the schema of the definition. Change a type or a description
where the schema declares it, and the form of this file in the generator's `python.rs`.
"""

from zirbana._values import Declaration, build
import zirbana

lazy from zirbana._lists import ListOf

__all__ = ["Droplet", "Postgres", "Spaces", "Vpc", "Zone", "droplet", "postgres", "spaces", "vpc", "zone"]



class Droplet(Declaration):
    """A Droplet size and region. Without `image`, the plan prices the offering and creates nothing."""

    __slots__ = ()


def droplet(
    *,
    size: str,
    credential: str | None = None,
    image: str | None = None,
    ipv6: bool | None = None,
    region: str | None = None,
    subnet: str | None = None,
    vpc: str | None = None,
) -> Droplet:
    """A Droplet size and region. Without `image`, the plan prices the offering and creates nothing.

    Args:
        size: The size slug of the Droplet.
        credential: Credential variable prefix for DigitalOcean.
        image: An image slug or numeric ID in the region.
        region: A region slug. Omit it to discover the size in every offered region. Required with `image`.
        subnet: An existing subnet UUID. Omit when a declared subnet assigns this machine.
        vpc: VPC UUID. Omit to use the regional default VPC.
    """
    return build(
        Droplet,
        {
            "size": size,
            "credential": credential,
            "image": image,
            "ipv6": ipv6,
            "region": region,
            "subnet": subnet,
            "vpc": vpc,
        },
        tag="digitalocean.droplet",
    )


class Postgres(Declaration):
    """DigitalOcean Managed PostgreSQL. New clusters require databases without extensions, schema files, queues or streams."""

    __slots__ = ()


def postgres(*, region: str, size: str, credential: str | None = None) -> Postgres:
    """DigitalOcean Managed PostgreSQL. New clusters require databases without extensions, schema files, queues or streams.

    Args:
        region: The DigitalOcean region slug.
        size: The database plan size slug.
    """
    return build(Postgres, {"region": region, "size": size, "credential": credential}, tag="digitalocean.postgres")


class Spaces(Declaration):
    """DigitalOcean Spaces for app object storage. Provisioning is unavailable."""

    __slots__ = ()


def spaces(*, region: str, credential: str | None = None) -> Spaces:
    """DigitalOcean Spaces for app object storage. Provisioning is unavailable.

    Args:
        region: Provider region for the bucket.
        credential: Credential variable prefix for the provider account.
    """
    return build(Spaces, {"region": region, "credential": credential}, tag="digitalocean.spaces")


class Vpc(Declaration):
    """Declaration that `digitalocean.vpc()` makes."""

    __slots__ = ()


def vpc(region: str, /, *, credential: str | None = None) -> Vpc:
    """Declaration that `digitalocean.vpc()` makes."""
    return build(Vpc, {"region": region, "credential": credential}, tag="digitalocean.vpc")


class Zone(Declaration):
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
    protect: bool | None = None,
) -> Zone:
    """DigitalOcean DNS zone in the account selected by the credentials.

    Args:
        domain: Domain of the zone. The document writes it as `zone:<domain>`.
        adopt: Native ID of an existing object to take over. The engine then manages it as one it created.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
    """
    return build(
        Zone,
        {
            "id": f"zone:{domain}",
            "adopt": adopt,
            "aliases": aliases,
            "credential": credential,
            "existing": existing,
            "protect": protect,
        },
        tag="digitalocean.zone",
    )
