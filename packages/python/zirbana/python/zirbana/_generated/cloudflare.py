# --- [DECLARATIONS] --------------------------------------------------------------------

from typing import Literal, overload
from zirbana import _generated, _kernel

__all__ = ["r2", "zone"]

@overload
def r2() -> Literal["cloudflare.r2"]:
    """Cloudflare R2 for app object storage."""
@overload
def r2(bucket: str, /) -> _generated.BucketCloudflareR2:
    ...
def r2(bucket: str | None = None, /) -> Literal["cloudflare.r2"] | _generated.BucketCloudflareR2:
    """A bucket of Cloudflare R2.

    Args:
        bucket: Name of the bucket: 3 to 63 lowercase letters, digits, and hyphens, with no hyphen at either end, unique within its account.
    """
    return _kernel.written("cloudflare.r2" if bucket is None else {"cloudflare.r2": {"bucket": bucket}})

def zone(domain: str, /, *, account: str | None = None) -> _generated.ZoneCloudflareZone:
    """A Cloudflare zone, resolved by exact domain and optional account.

    Args:
        domain: The identity of the zone, including its domain.
        account: The Cloudflare account ID. Omit it when the credential can read exactly one zone with this domain.
    """
    return _kernel.written({"cloudflare.zone": {"id": _generated.ZoneId(_kernel.named("zone", domain, "cloudflare.zone", "domain")), **({"account": account} if account is not None else {})}})
