# --- [DECLARATIONS] --------------------------------------------------------------------

from types import EllipsisType
from zirbana import _generated, _kernel

__all__ = ["tailnet"]

def tailnet(tailnet: str, /, *, credential: str | None | EllipsisType = ...) -> _generated.NetworkTailscaleTailnet:
    return _kernel.written({"tailscale.tailnet": {"tailnet": tailnet, **({"credential": None if credential is None else credential} if not (isinstance(credential, EllipsisType)) else {})}})
