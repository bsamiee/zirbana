# --- [DECLARATIONS] ---------------------------------------------------------------------

from typing import cast
import zirbana
import zirbana._values

__all__ = ["tailnet"]

def tailnet(tailnet: str, /, *, credential: str | None = None) -> zirbana.MeshTailscaleTailnet:
    return cast(zirbana.MeshTailscaleTailnet, zirbana._values.written("Mesh", {"tailnet": tailnet, "credential": credential}, tag="tailscale.tailnet"))
