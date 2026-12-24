# --- [DECLARATIONS] ---------------------------------------------------------------------

from typing import cast
import zirbana
import zirbana._values

__all__ = ["tailnet"]

def tailnet(tailnet: str, /, *, credential: str | None = None) -> zirbana.MeshTailscaleTailnet:
    return cast(zirbana.MeshTailscaleTailnet, zirbana._values.build({"builder":"tailscale.tailnet","kind":"Mesh","tag":"tailscale.tailnet","arguments":["tailnet"]}, {"tailnet": tailnet, "credential": credential}))
