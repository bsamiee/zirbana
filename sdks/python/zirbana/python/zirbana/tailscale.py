# --- [DECLARATIONS] ---------------------------------------------------------------------

from types import EllipsisType
import zirbana
import zirbana._values

__all__ = ["tailnet"]

def tailnet(tailnet: str, /, *, credential: str | None | EllipsisType = ...) -> zirbana.NetworkTailscaleTailnet:
    return zirbana._values.written({"tailscale.tailnet": {"tailnet": tailnet, **({"credential": credential} if not (isinstance(credential, EllipsisType)) else {})}})
