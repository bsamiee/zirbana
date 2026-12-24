# --- [DECLARATIONS] ---------------------------------------------------------------------

from types import EllipsisType
import zirbana
import zirbana._values

__all__ = ["droplet", "postgres", "server", "spaces", "vpc", "zone"]

def server(*, credential: str | None | EllipsisType = ..., region: str | None | EllipsisType = ..., size: str) -> zirbana.CapacityDigitaloceanServer:
    """DigitalOcean Droplet size and optional region.

    Args:
        credential: Credential variable prefix for DigitalOcean.
        region: A region slug. Omit it to discover the size in every offered region.
        size: The size slug of the Droplet.
    """
    return zirbana._values.written({"digitalocean.server": {**({"credential": credential} if not (isinstance(credential, EllipsisType)) else {}), **({"region": region} if not (isinstance(region, EllipsisType)) else {}), "size": size}})

def postgres(*, credential: str | None | EllipsisType = ..., region: str, size: str) -> zirbana.HostedServiceDigitaloceanPostgres:
    """DigitalOcean Managed PostgreSQL. New clusters require databases without extensions, schema files, queues or streams.

    Args:
        region: The DigitalOcean region slug.
        size: The database plan size slug.
    """
    return zirbana._values.written({"digitalocean.postgres": {**({"credential": credential} if not (isinstance(credential, EllipsisType)) else {}), "region": region, "size": size}})

def spaces(*, credential: str | None | EllipsisType = ..., region: str) -> zirbana.HostedServiceDigitaloceanSpaces:
    """DigitalOcean Spaces for app object storage. Provisioning is unavailable.

    Args:
        credential: Credential variable prefix for the provider account.
        region: Provider region for the bucket.
    """
    return zirbana._values.written({"digitalocean.spaces": {**({"credential": credential} if not (isinstance(credential, EllipsisType)) else {}), "region": region}})

def vpc(region: str, /, *, credential: str | None | EllipsisType = ..., existing: str | None | EllipsisType = ...) -> zirbana.NetworkProviderDigitaloceanVpc:
    return zirbana._values.written({"digitalocean.vpc": {"region": region, **({"credential": credential} if not (isinstance(credential, EllipsisType)) else {}), **({"existing": existing} if not (isinstance(existing, EllipsisType)) else {})}})

def droplet(image: str, /, *, ipv6: bool | None = None, subnet: str | None | EllipsisType = ..., vpc: str | None | EllipsisType = ...) -> zirbana.ServerDigitaloceanDroplet:
    return zirbana._values.written({"digitalocean.droplet": {"image": image, **({"ipv6": ipv6} if not (ipv6 is None) else {}), **({"subnet": subnet} if not (isinstance(subnet, EllipsisType)) else {}), **({"vpc": vpc} if not (isinstance(vpc, EllipsisType)) else {})}})

def zone(domain: str, /, *, credential: str | None | EllipsisType = ...) -> zirbana.ZoneDigitaloceanZone:
    """DigitalOcean DNS zone in the account selected by the credentials."""
    return zirbana._values.written({"digitalocean.zone": {"id": zirbana.ZoneId(zirbana._values.named("zone", domain, "digitalocean.zone", "domain")), **({"credential": credential} if not (isinstance(credential, EllipsisType)) else {})}})
