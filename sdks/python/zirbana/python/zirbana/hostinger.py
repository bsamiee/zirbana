# --- [DECLARATIONS] --------------------------------------------------------------------

from types import EllipsisType
from zirbana import definition
import zirbana.values

__all__ = ["order", "vps"]

def vps(*, credential: str | None | EllipsisType = ..., data_center: int | None | EllipsisType = ..., plan: str) -> definition.CapacityHostingerVps:
    return zirbana.values.written({"hostinger.vps": {**({"credential": credential} if not (isinstance(credential, EllipsisType)) else {}), **({"dataCenter": data_center} if not (isinstance(data_center, EllipsisType)) else {}), "plan": plan}})

def order(price: str, template: int, /, *, payment_method: int | None | EllipsisType = ..., post_install_script: int | None | EllipsisType = ..., user: definition.UserName | None = None) -> definition.ServerHostingerOrder:
    return zirbana.values.written({"hostinger.order": {"price": price, "template": template, **({"paymentMethod": payment_method} if not (isinstance(payment_method, EllipsisType)) else {}), **({"postInstallScript": post_install_script} if not (isinstance(post_install_script, EllipsisType)) else {}), **({"user": user} if not (user is None) else {})}})
