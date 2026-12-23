# --- [DECLARATIONS] --------------------------------------------------------------------

from types import EllipsisType
from zirbana import definition
import zirbana.values

__all__ = ["tailnet"]

def tailnet(tailnet: str, /, *, credential: str | None | EllipsisType = ...) -> definition.NetworkTailscaleTailnet:
    return zirbana.values.written({"tailscale.tailnet": {"tailnet": tailnet, **({"credential": credential} if not (isinstance(credential, EllipsisType)) else {})}})
