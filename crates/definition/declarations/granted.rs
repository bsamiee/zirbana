// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

#![cfg_attr(rustfmt, rustfmt::skip)]

use crate::declaration::Body;

// --- [TYPES] ---------------------------------------------------------------------------

crate::declaration::types! {
    Container by container;
    Process by process;
}

impl Container {
    /// Address in a definition, as commands, plans and records name it.
    pub fn address(&self) -> String { self.0.address() }
    pub fn public_url(&self) -> crate::Expression<crate::Public> { self.0.output("publicUrl") }
}

impl Process {
    /// Address in a definition, as commands, plans and records name it.
    pub fn address(&self) -> String { self.0.address() }
    pub fn public_url(&self) -> crate::Expression<crate::Public> { self.0.output("publicUrl") }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

/// Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one.
#[track_caller]
pub fn bucket(address: impl Into<String>) -> crate::Bucket<crate::Granted> { crate::Bucket(Body::granted(address)) }

/// Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one.
#[track_caller]
pub fn cache(address: impl Into<String>) -> crate::Cache<crate::Granted> { crate::Cache(Body::granted(address)) }

/// Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one.
#[track_caller]
pub fn container(address: impl Into<String>) -> Container { Container(Body::granted(address)) }

/// Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one.
#[track_caller]
pub fn database(address: impl Into<String>) -> crate::Postgres<crate::Granted> { crate::Postgres(Body::granted(address)) }

/// Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one.
#[track_caller]
pub fn kv(address: impl Into<String>) -> crate::Kv<crate::Granted> { crate::Kv(Body::granted(address)) }

/// Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one.
#[track_caller]
pub fn machine(address: impl Into<String>) -> crate::Machine<crate::Granted> { crate::Machine(Body::granted(address)) }

/// Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one.
#[track_caller]
pub fn process(address: impl Into<String>) -> Process { Process(Body::granted(address)) }
