# --- [DECLARATIONS] ---------------------------------------------------------------------

from types import EllipsisType
import zirbana
import zirbana._values

__all__ = ["b2"]

def b2(bucket: str, /, *, credential: str | None | EllipsisType = ...) -> zirbana.BucketBackblazeB2:
    """Existing Backblaze B2 bucket for backups. The bucket region comes from the account credentials.

    Args:
        bucket: Provider-assigned bucket name.
        credential: Credential variable prefix for the bucket's account.
    """
    return zirbana._values.written({"backblaze.b2": {"bucket": bucket, **({"credential": credential} if not (isinstance(credential, EllipsisType)) else {})}})
