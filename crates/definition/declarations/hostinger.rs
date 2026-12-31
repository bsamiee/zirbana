// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

#![cfg_attr(rustfmt, rustfmt::skip)]

use crate::declaration::Body;

// --- [TYPES] ---------------------------------------------------------------------------

crate::declaration::types! {
    /// Purchase and set up a prepaid VPS in the selected data center.
    Order from serde_json::Value;
    Vps by vps;
}

impl Order {
    /// - `price`: The catalog price item ID including the selected currency and prepaid term.
    pub fn new(price: impl Into<String>, template: impl Into<i64>) -> Self { Self(Body::default().with("price", price).with("template", template)) }
    pub fn payment_method(self, payment_method: impl Into<i64>) -> Self { Self(self.0.with("paymentMethod", payment_method)) }
    pub fn post_install_script(self, post_install_script: impl Into<i64>) -> Self { Self(self.0.with("postInstallScript", post_install_script)) }
}

impl Vps {
    /// Credential variable prefix for Hostinger.
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", credential)) }
    /// The VPS data center ID. Omit it to discover every VPS data center the account can see. Required with `order`.
    pub fn data_center(self, data_center: impl Into<i64>) -> Self { Self(self.0.with("dataCenter", data_center)) }
    pub fn order(self, order: impl Into<Order>) -> Self { Self(self.0.with("order", order)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

/// A VPS plan in the Hostinger billing catalog.
///
/// Without `order`, the plan prices the offering and creates nothing.
///
/// - `plan`: The billing catalog item ID of the VPS plan.
#[track_caller]
pub fn vps(plan: impl Into<String>) -> Vps { Vps(Body::declared("vps", Some("hostinger.vps"), None).with("plan", plan)) }
