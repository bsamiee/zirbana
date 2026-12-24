# --- [DECLARATIONS] ---------------------------------------------------------------------

from types import EllipsisType
from typing import Literal, TypedDict, overload
import zirbana
import zirbana._values

__all__ = ["Edge", "EdgeCloudflareTunnel", "r2", "tunnel", "zone"]

type Edge = EdgeCloudflareTunnel

type _EdgeCloudflareTunnelCloudflareTunnel = zirbana.Tunnel
EdgeCloudflareTunnel = TypedDict("EdgeCloudflareTunnel", {"cloudflare.tunnel": _EdgeCloudflareTunnelCloudflareTunnel})

@overload
def r2() -> Literal["cloudflare.r2"]:
    """Cloudflare R2 for app object storage. Provisioning is unavailable."""
@overload
def r2(bucket: str, /, *, credential: str | None | EllipsisType = ...) -> zirbana.BucketCloudflareR2:
    ...
def r2(bucket: str | None = None, /, *, credential: str | None | EllipsisType = ...) -> Literal["cloudflare.r2"] | zirbana.BucketCloudflareR2:
    """Existing Cloudflare R2 bucket. Authenticate with R2 S3 credentials.

    Args:
        bucket: Provider-assigned bucket name.
        credential: Credential variable prefix for the bucket's account.
    """
    return zirbana._values.written("cloudflare.r2" if bucket is None else {"cloudflare.r2": {"bucket": bucket, **({"credential": credential} if not (isinstance(credential, EllipsisType)) else {})}})

def tunnel(*, cache: bool | None = None, credential: str | None | EllipsisType = ...) -> EdgeCloudflareTunnel:
    return zirbana._values.written({"cloudflare.tunnel": {**({"cache": cache} if not (cache is None) else {}), **({"credential": credential} if not (isinstance(credential, EllipsisType)) else {})}})

def zone(domain: str, /, *, account: str | None | EllipsisType = ..., credential: str | None | EllipsisType = ...) -> zirbana.ZoneCloudflareZone:
    """Cloudflare zone located by exact domain and optional account.

    Args:
        domain: Zone domain, serialized as `zone:<domain>`.
        account: The Cloudflare account ID. Omit it when the credential can read exactly one zone with this domain.
    """
    return zirbana._values.written({"cloudflare.zone": {"id": zirbana.ZoneId(zirbana._values.named("zone", domain, "cloudflare.zone", "domain")), **({"account": account} if not (isinstance(account, EllipsisType)) else {}), **({"credential": credential} if not (isinstance(credential, EllipsisType)) else {})}})
