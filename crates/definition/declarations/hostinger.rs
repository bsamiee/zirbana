// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

#![cfg_attr(rustfmt, rustfmt::skip)]

// --- [TYPES] ---------------------------------------------------------------------------

crate::declaration::record! {
    /// Purchase and set up a prepaid VPS in the selected data center.
    Order(
        /// The catalog price item ID including the selected currency and prepaid term.
        price: String,
        template: i64,
    ) {
        payment_method = "paymentMethod": i64;
        post_install_script = "postInstallScript": i64;
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

crate::declaration::handle! {
    /// A VPS plan in the Hostinger billing catalog. Without `order`, the plan prices the offering and creates nothing.
    pub fn vps(
        /// The billing catalog item ID of the VPS plan.
        plan: String,
    ) -> Vps {
        kind { tag: "hostinger.vps" }
        options {
            /// Credential variable prefix for Hostinger.
            credential: String;
            /// The VPS data center ID. Omit it to discover every VPS data center the account can see. Required with `order`.
            data_center = "dataCenter": i64;
            order: Order;
        }
    }
}
