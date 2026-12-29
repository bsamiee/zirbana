// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

#![cfg_attr(rustfmt, rustfmt::skip)]

// --- [TYPES] ---------------------------------------------------------------------------

crate::declaration::record! {
    /// Purchase and set up a prepaid VPS in the selected data center.
    Order;
}

impl Order {
    pub fn payment_method(self, payment_method: impl Into<i64>) -> Self { Self(self.0.with("paymentMethod", crate::declaration::Content::integer(payment_method))) }

    pub fn post_install_script(self, post_install_script: impl Into<i64>) -> Self { Self(self.0.with("postInstallScript", crate::declaration::Content::integer(post_install_script))) }

    /// The catalog price item ID including the selected currency and prepaid term.
    pub fn price(self, price: impl Into<String>) -> Self { Self(self.0.with("price", crate::declaration::Content::text(price))) }

    pub fn template(self, template: impl Into<i64>) -> Self { Self(self.0.with("template", crate::declaration::Content::integer(template))) }
}

crate::declaration::handle! {
    /// A VPS plan in the Hostinger billing catalog. Without `order`, the plan prices the offering and creates nothing.
    Vps = crate::declaration::Kind { builder: "vps", tag: Some("hostinger.vps"), identity: None, shared: None, segment: None, child: None };
}

impl Vps {
    /// Credential variable prefix for Hostinger.
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", crate::declaration::Content::text(credential))) }

    /// The VPS data center ID. Omit it to discover every VPS data center the account can see. Required with `order`.
    pub fn data_center(self, data_center: impl Into<i64>) -> Self { Self(self.0.with("dataCenter", crate::declaration::Content::integer(data_center))) }

    pub fn order(self, order: impl Into<Order>) -> Self { Self(self.0.with("order", Order::into_content(order.into()))) }

    /// The billing catalog item ID of the VPS plan.
    pub fn plan(self, plan: impl Into<String>) -> Self { Self(self.0.with("plan", crate::declaration::Content::text(plan))) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

/// A VPS plan in the Hostinger billing catalog. Without `order`, the plan prices the offering and creates nothing.
#[track_caller]
pub fn vps() -> Vps { Vps(crate::declaration::Declaration::new(&Vps::KIND)) }
