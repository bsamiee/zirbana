# --- [DECLARATIONS] ---------------------------------------------------------------------

from collections.abc import MutableSequence
from typing import NotRequired, TypedDict, cast
import zirbana
import zirbana._values

__all__ = ["DigitaloceanDroplet", "DigitaloceanPostgres", "DigitaloceanZone", "droplet", "postgres", "spaces", "vpc", "zone"]

class DigitaloceanDroplet(TypedDict):
    """A Droplet size and region. Without `image`, the plan prices the offering and creates nothing."""

    credential: NotRequired[str]
    """Credential variable prefix for DigitalOcean."""
    image: NotRequired[str]
    """An image slug or numeric ID in the region."""
    ipv6: NotRequired[bool]
    region: NotRequired[str]
    """A region slug. Omit it to discover the size in every offered region. Required with `image`."""
    size: str
    """The size slug of the Droplet."""
    subnet: NotRequired[str]
    """An existing subnet UUID. Omit when a declared subnet assigns this machine."""
    vpc: NotRequired[str]
    """VPC UUID. Omit to use the regional default VPC."""

class DigitaloceanPostgres(TypedDict):
    """DigitalOcean Managed PostgreSQL. New clusters require databases without extensions, schema files, queues or streams."""

    credential: NotRequired[str]
    region: str
    """The DigitalOcean region slug."""
    size: str
    """The database plan size slug."""

class DigitaloceanZone(TypedDict):
    adopt: NotRequired[str]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    aliases: NotRequired[MutableSequence[zirbana.Address] | tuple[zirbana.Address, ...]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    credential: NotRequired[str]
    existing: NotRequired[str]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    id: str
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""

def droplet(*, credential: str | None = None, image: str | None = None, ipv6: bool | None = None, region: str | None = None, size: str, subnet: str | None = None, vpc: str | None = None) -> zirbana.CapacityDigitaloceanDroplet:
    """A Droplet size and region. Without `image`, the plan prices the offering and creates nothing.

    Args:
        credential: Credential variable prefix for DigitalOcean.
        image: An image slug or numeric ID in the region.
        region: A region slug. Omit it to discover the size in every offered region. Required with `image`.
        size: The size slug of the Droplet.
        subnet: An existing subnet UUID. Omit when a declared subnet assigns this machine.
        vpc: VPC UUID. Omit to use the regional default VPC.
    """
    return cast(zirbana.CapacityDigitaloceanDroplet, zirbana._values.written("Capacity", {"credential": credential, "image": image, "ipv6": ipv6, "region": region, "size": size, "subnet": subnet, "vpc": vpc}, tag="digitalocean.droplet"))

def postgres(*, credential: str | None = None, region: str, size: str) -> zirbana.HostedServiceDigitaloceanPostgres:
    """DigitalOcean Managed PostgreSQL. New clusters require databases without extensions, schema files, queues or streams.

    Args:
        region: The DigitalOcean region slug.
        size: The database plan size slug.
    """
    return cast(zirbana.HostedServiceDigitaloceanPostgres, zirbana._values.written("HostedService", {"credential": credential, "region": region, "size": size}, tag="digitalocean.postgres"))

def spaces(*, credential: str | None = None, region: str) -> zirbana.HostedServiceDigitaloceanSpaces:
    """DigitalOcean Spaces for app object storage. Provisioning is unavailable.

    Args:
        credential: Credential variable prefix for the provider account.
        region: Provider region for the bucket.
    """
    return cast(zirbana.HostedServiceDigitaloceanSpaces, zirbana._values.written("HostedService", {"credential": credential, "region": region}, tag="digitalocean.spaces"))

def vpc(region: str, /, *, credential: str | None = None) -> zirbana.NetworkProviderDigitaloceanVpc:
    return cast(zirbana.NetworkProviderDigitaloceanVpc, zirbana._values.written("NetworkProvider", {"region": region, "credential": credential}, tag="digitalocean.vpc"))

def zone(domain: str, /, *, adopt: str | None = None, aliases: MutableSequence[zirbana.Address] | tuple[zirbana.Address, ...] | None = None, credential: str | None = None, existing: str | None = None, protect: bool | None = None) -> zirbana.ZoneDigitaloceanZone:
    """DigitalOcean DNS zone in the account selected by the credentials.

    Args:
        adopt: Native ID of an existing object to take over. The engine then manages it as one it created.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
    """
    identity = f"zone:{domain}"
    return cast(zirbana.ZoneDigitaloceanZone, zirbana._values.written("Zone", {"id": identity, "adopt": adopt, "aliases": aliases, "credential": credential, "existing": existing, "protect": protect}, tag="digitalocean.zone"))
