// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

#![cfg_attr(rustfmt, rustfmt::skip)]

// --- [OPERATIONS] ----------------------------------------------------------------------

crate::declaration::handle! {
    /// Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one.
    pub fn bucket(address: String => recorded()) -> Bucket at stated {
        kind { segment: "bucket" }
        outputs {
            crate::Public { access_key_id = "accessKeyId", authority, bucket, endpoint, force_path_style = "forcePathStyle", region, request_checksum_calculation = "requestChecksumCalculation", tls }
            crate::Private { secret_access_key = "secretAccessKey" }
        }
    }
}

crate::declaration::handle! {
    /// Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one.
    pub fn cache(address: String => recorded()) -> Cache at stated {
        kind { segment: "cache" }
        outputs {
            crate::Public { authority, host, port, prefix, tls, user }
            crate::Private { password, url }
        }
    }
}

crate::declaration::handle! {
    /// Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one.
    pub fn container(address: String => recorded()) -> Container at stated {
        kind { segment: "container" }
        outputs {
            crate::Public { public_url = "publicUrl" }
        }
    }
}

crate::declaration::handle! {
    /// Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one.
    pub fn database(address: String => recorded()) -> Database at stated {
        kind { segment: "database" }
        outputs {
            crate::Public { authority, database, host, port, tls, user }
            crate::Private { password, pool_url = "poolUrl", read_url = "readUrl", url }
        }
    }
}

crate::declaration::handle! {
    /// Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one.
    pub fn kv(address: String => recorded()) -> Kv at stated {
        kind { segment: "kv" }
        outputs {
            crate::Public { authority, host, port, prefix, tls, user }
            crate::Private { password, url }
        }
    }
}

crate::declaration::handle! {
    /// Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one.
    pub fn machine(address: String => recorded()) -> Machine at stated {
        kind { segment: "machine" }
        outputs {
            crate::Public { host }
        }
    }
}

crate::declaration::handle! {
    /// Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one.
    pub fn process(address: String => recorded()) -> Process at stated {
        kind { segment: "process" }
        outputs {
            crate::Public { public_url = "publicUrl" }
        }
    }
}
