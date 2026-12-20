# --- [DECLARATIONS] --------------------------------------------------------------------

from types import EllipsisType
from zirbana import _generated, _kernel

__all__ = ["b2"]

def b2(bucket: str, /, *, credential: str | None | EllipsisType = ...) -> _generated.BucketBackblazeB2:
    """A bucket of Backblaze B2, which holds a backup alone and serves no app's object storage.

    Args:
        bucket: Name of the bucket: 6 to 63 lowercase letters, digits, and hyphens, with no hyphen at either end, never starting `b2-`, unique across every account.
        credential: Prefix of the credential variables for this account.
    """
    return _kernel.written({"backblaze.b2": {"bucket": bucket, **({"credential": None if credential is None else credential} if not (isinstance(credential, EllipsisType)) else {})}})
