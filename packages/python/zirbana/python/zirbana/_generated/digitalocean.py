# --- [DECLARATIONS] --------------------------------------------------------------------

from zirbana import _generated, _kernel

__all__ = ["droplet", "postgres", "server", "spaces", "zone"]

def server(*, region: str | None = None, size: str) -> _generated.CapacityDigitaloceanServer:
    """A Droplet DigitalOcean rents, by its size and an optional region.

    Args:
        region: A region slug. Omit it to discover the size in every offered region.
        size: The size slug of the Droplet.
    """
    return _kernel.written({"digitalocean.server": {**({"region": region} if region is not None else {}), "size": size}})

def postgres(*, region: str, size: str) -> _generated.FormDigitaloceanPostgres:
    return _kernel.written({"digitalocean.postgres": {"region": region, "size": size}})

def spaces(*, region: str) -> _generated.FormDigitaloceanSpaces:
    return _kernel.written({"digitalocean.spaces": {"region": region}})

def droplet(image: str, /, *, ipv6: bool | None = None, vpc: str | None = None) -> _generated.ServerDigitaloceanDroplet:
    return _kernel.written({"digitalocean.droplet": {"image": image, **({"ipv6": ipv6} if ipv6 is not None else {}), **({"vpc": vpc} if vpc is not None else {})}})

def zone(domain: str, /) -> _generated.ZoneDigitaloceanZone:
    """A DNS domain in the DigitalOcean account authorized by the credential.

    Args:
        domain: The identity of the zone, including its domain.
    """
    return _kernel.written({"digitalocean.zone": {"id": _generated.ZoneId(_kernel.named("zone", domain, "digitalocean.zone", "domain"))}})
