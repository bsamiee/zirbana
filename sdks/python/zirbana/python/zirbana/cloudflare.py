# --- [DECLARATIONS] --------------------------------------------------------------------

from types import EllipsisType
from typing import Literal, TypedDict, overload
from zirbana import definition
import zirbana.values

__all__ = ["Edge", "EdgeCloudflareTunnel", "r2", "tunnel", "zone"]

type Edge = EdgeCloudflareTunnel

type _EdgeCloudflareTunnelCloudflareTunnel = definition.Tunnel
EdgeCloudflareTunnel = TypedDict("EdgeCloudflareTunnel", {"cloudflare.tunnel": _EdgeCloudflareTunnelCloudflareTunnel})

@overload
def r2() -> Literal["cloudflare.r2"]:
    """Cloudflare R2 for app object storage."""
@overload
def r2(bucket: str, /, *, credential: str | None | EllipsisType = ...) -> definition.BucketCloudflareR2:
    ...
def r2(bucket: str | None = None, /, *, credential: str | None | EllipsisType = ...) -> Literal["cloudflare.r2"] | definition.BucketCloudflareR2:
    """A bucket of Cloudflare R2.

    Args:
        bucket: Name of the bucket: 3 to 63 lowercase letters, digits, and hyphens, with no hyphen at either end, unique within its account.
        credential: Prefix of the R2 endpoint and credential variables for this account.
    """
    return zirbana.values.written("cloudflare.r2" if bucket is None else {"cloudflare.r2": {"bucket": bucket, **({"credential": credential} if not (isinstance(credential, EllipsisType)) else {})}})

def tunnel(*, cache: bool | None = None, credential: str | None | EllipsisType = ...) -> EdgeCloudflareTunnel:
    return zirbana.values.written({"cloudflare.tunnel": {**({"cache": cache} if not (cache is None) else {}), **({"credential": credential} if not (isinstance(credential, EllipsisType)) else {})}})

def zone(domain: str, /, *, account: str | None | EllipsisType = ..., credential: str | None | EllipsisType = ...) -> definition.ZoneCloudflareZone:
    """A Cloudflare zone, resolved by exact domain and optional account.

    Args:
        domain: The identity of the zone, including its domain.
        account: The Cloudflare account ID. Omit it when the credential can read exactly one zone with this domain.
    """
    return zirbana.values.written({"cloudflare.zone": {"id": definition.ZoneId(zirbana.values.named("zone", domain, "cloudflare.zone", "domain")), **({"account": account} if not (isinstance(account, EllipsisType)) else {}), **({"credential": credential} if not (isinstance(credential, EllipsisType)) else {})}})
