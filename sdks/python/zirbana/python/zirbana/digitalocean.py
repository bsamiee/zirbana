# --- [DECLARATIONS] --------------------------------------------------------------------

from types import EllipsisType
from zirbana import definition
import zirbana.values

__all__ = ["droplet", "postgres", "server", "spaces", "vpc", "zone"]

def server(*, credential: str | None | EllipsisType = ..., region: str | None | EllipsisType = ..., size: str) -> definition.CapacityDigitaloceanServer:
    """A Droplet DigitalOcean rents, by its size and an optional region.

    Args:
        credential: Prefix of the credential variables for this account.
        region: A region slug. Omit it to discover the size in every offered region.
        size: The size slug of the Droplet.
    """
    return zirbana.values.written({"digitalocean.server": {**({"credential": credential} if not (isinstance(credential, EllipsisType)) else {}), **({"region": region} if not (isinstance(region, EllipsisType)) else {}), "size": size}})

def postgres(*, credential: str | None | EllipsisType = ..., region: str, size: str) -> definition.FormDigitaloceanPostgres:
    return zirbana.values.written({"digitalocean.postgres": {**({"credential": credential} if not (isinstance(credential, EllipsisType)) else {}), "region": region, "size": size}})

def spaces(*, credential: str | None | EllipsisType = ..., region: str) -> definition.FormDigitaloceanSpaces:
    return zirbana.values.written({"digitalocean.spaces": {**({"credential": credential} if not (isinstance(credential, EllipsisType)) else {}), "region": region}})

def vpc(region: str, /, *, credential: str | None | EllipsisType = ..., existing: str | None | EllipsisType = ...) -> definition.NetworkProviderDigitaloceanVpc:
    return zirbana.values.written({"digitalocean.vpc": {"region": region, **({"credential": credential} if not (isinstance(credential, EllipsisType)) else {}), **({"existing": existing} if not (isinstance(existing, EllipsisType)) else {})}})

def droplet(image: str, /, *, ipv6: bool | None = None, subnet: str | None | EllipsisType = ..., vpc: str | None | EllipsisType = ...) -> definition.ServerDigitaloceanDroplet:
    return zirbana.values.written({"digitalocean.droplet": {"image": image, **({"ipv6": ipv6} if not (ipv6 is None) else {}), **({"subnet": subnet} if not (isinstance(subnet, EllipsisType)) else {}), **({"vpc": vpc} if not (isinstance(vpc, EllipsisType)) else {})}})

def zone(domain: str, /, *, credential: str | None | EllipsisType = ...) -> definition.ZoneDigitaloceanZone:
    """A DNS domain in the DigitalOcean account authorized by the credential."""
    return zirbana.values.written({"digitalocean.zone": {"id": definition.ZoneId(zirbana.values.named("zone", domain, "digitalocean.zone", "domain")), **({"credential": credential} if not (isinstance(credential, EllipsisType)) else {})}})
