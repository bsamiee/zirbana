# --- [DECLARATIONS] --------------------------------------------------------------------

from zirbana import _generated, _kernel

__all__ = ["tailnet"]

def tailnet(tailnet: str, /) -> _generated.NetworkTailscaleTailnet:
    return _kernel.written({"tailscale.tailnet": {"tailnet": tailnet}})
