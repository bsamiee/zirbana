use core::num::NonZero;

use crate::machine::{Login, Offering, ProviderLocation, ProviderScope};
use crate::names::VariableName;
use crate::provider::ProviderName;
use crate::schema::record;

// --- [TYPES] ---------------------------------------------------------------------------

#[record(PartialOrd, Ord)]
#[schemars(rename = "hostinger.Vps", description = "A VPS plan in the Hostinger billing catalog. Without `order`, the plan prices the offering and creates nothing.")]
pub struct Vps {
    #[schemars(description = "The billing catalog item ID of the VPS plan.")]
    pub plan: ProviderName,
    #[schemars(description = "The VPS data center ID. Omit it to discover every VPS data center the account can see. Required with `order`.")]
    pub data_center: Option<NonZero<u64>> = None,
    pub order: Option<Order> = None,
    #[schemars(description = "Credential variable prefix for Hostinger.")]
    pub credential: Option<VariableName> = None,
}

impl Vps {
    pub(crate) fn offering(&self) -> Offering<'_> {
        Offering {
            scope: ProviderScope { credential: self.credential.as_ref(), location: ProviderLocation::Hostinger { data_center: self.data_center } },
            launches: self.order.is_some(),
            lacks: self.data_center.is_none().then_some("a Hostinger data center"),
            login: match self.order {
                Some(Order { post_install_script: Some(_), .. }) => Login::Any,
                _ => Login::Root,
            },
            assets: &[],
            ..
        }
    }
}

#[record(PartialOrd, Ord)]
#[schemars(rename = "hostinger.Order", description = "Purchase and set up a prepaid VPS in the selected data center.")]
pub struct Order {
    #[schemars(description = "The catalog price item ID including the selected currency and prepaid term.")]
    pub price: ProviderName,
    pub template: NonZero<u64>,
    pub payment_method: Option<NonZero<u64>> = None,
    pub post_install_script: Option<NonZero<u64>> = None,
}
