# --- [DECLARATIONS] ---------------------------------------------------------------------

from types import EllipsisType
import zirbana
import zirbana._values

__all__ = ["order", "vps"]

def vps(*, credential: str | None | EllipsisType = ..., data_center: int | None | EllipsisType = ..., plan: str) -> zirbana.CapacityHostingerVps:
    """A VPS plan in the Hostinger billing catalog.

    Args:
        credential: Credential variable prefix for Hostinger.
        data_center: The VPS data center ID. Omit it to discover every VPS data center the account can see.
        plan: The billing catalog item ID of the VPS plan.
    """
    return zirbana._values.written({"hostinger.vps": {**({"credential": credential} if not (isinstance(credential, EllipsisType)) else {}), **({"dataCenter": data_center} if not (isinstance(data_center, EllipsisType)) else {}), "plan": plan}})

def order(price: str, template: int, /, *, payment_method: int | None | EllipsisType = ..., post_install_script: int | None | EllipsisType = ..., user: zirbana.UserName | None = None) -> zirbana.ServerHostingerOrder:
    """Order and set up a prepaid VPS in the selected data center.

    Args:
        price: The catalog price item ID including the selected currency and prepaid term.
    """
    return zirbana._values.written({"hostinger.order": {"price": price, "template": template, **({"paymentMethod": payment_method} if not (isinstance(payment_method, EllipsisType)) else {}), **({"postInstallScript": post_install_script} if not (isinstance(post_install_script, EllipsisType)) else {}), **({"user": user} if not (user is None) else {})}})
