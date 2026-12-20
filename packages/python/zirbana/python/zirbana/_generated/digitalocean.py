# --- [DECLARATIONS] --------------------------------------------------------------------

from types import EllipsisType
from zirbana import _generated, _kernel

__all__ = ["droplet", "postgres", "server", "spaces", "vpc", "zone"]

def server(*, credential: str | None | EllipsisType = ..., region: str | None | EllipsisType = ..., size: str) -> _generated.CapacityDigitaloceanServer:
    """A Droplet DigitalOcean rents, by its size and an optional region.

    Args:
        credential: Prefix of the credential variables for this account.
        region: A region slug. Omit it to discover the size in every offered region.
        size: The size slug of the Droplet.
    """
    return _kernel.written({"digitalocean.server": {**({"credential": None if credential is None else credential} if not (isinstance(credential, EllipsisType)) else {}), **({"region": None if region is None else region} if not (isinstance(region, EllipsisType)) else {}), "size": size}})

def postgres(*, credential: str | None | EllipsisType = ..., region: str, size: str) -> _generated.FormDigitaloceanPostgres:
    return _kernel.written({"digitalocean.postgres": {**({"credential": None if credential is None else credential} if not (isinstance(credential, EllipsisType)) else {}), "region": region, "size": size}})

def spaces(*, credential: str | None | EllipsisType = ..., region: str) -> _generated.FormDigitaloceanSpaces:
    return _kernel.written({"digitalocean.spaces": {**({"credential": None if credential is None else credential} if not (isinstance(credential, EllipsisType)) else {}), "region": region}})

def vpc(region: str, /, *, credential: str | None | EllipsisType = ..., existing: str | None | EllipsisType = ...) -> _generated.NetworkProviderDigitaloceanVpc:
    return _kernel.written({"digitalocean.vpc": {"region": region, **({"credential": None if credential is None else credential} if not (isinstance(credential, EllipsisType)) else {}), **({"existing": None if existing is None else existing} if not (isinstance(existing, EllipsisType)) else {})}})

def droplet(image: str, /, *, ipv6: bool | None = None, subnet: str | None | EllipsisType = ..., vpc: str | None | EllipsisType = ...) -> _generated.ServerDigitaloceanDroplet:
    return _kernel.written({"digitalocean.droplet": {"image": image, **({"ipv6": ipv6} if not (ipv6 is None) else {}), **({"subnet": None if subnet is None else subnet} if not (isinstance(subnet, EllipsisType)) else {}), **({"vpc": None if vpc is None else vpc} if not (isinstance(vpc, EllipsisType)) else {})}})

def zone(domain: str, /, *, credential: str | None | EllipsisType = ...) -> _generated.ZoneDigitaloceanZone:
    """A DNS domain in the DigitalOcean account authorized by the credential."""
    return _kernel.written({"digitalocean.zone": {"id": _generated.ZoneId(_kernel.named("zone", domain, "digitalocean.zone", "domain")), **({"credential": None if credential is None else credential} if not (isinstance(credential, EllipsisType)) else {})}})
