# --- [DECLARATIONS] ---------------------------------------------------------------------

from typing import cast
import zirbana
import zirbana._values

__all__ = ["b2"]

def b2(bucket: str, /, *, credential: str | None = None) -> zirbana.StoreBackblazeB2:
    """Existing Backblaze B2 bucket for backups. The bucket region comes from the account credentials.

    Args:
        bucket: Provider-assigned bucket name.
        credential: Credential variable prefix for the bucket's account.
    """
    return cast(zirbana.StoreBackblazeB2, zirbana._values.build({"builder":"backblaze.b2","kind":"Store","tag":"backblaze.b2","arguments":["bucket"]}, {"bucket": bucket, "credential": credential}))
