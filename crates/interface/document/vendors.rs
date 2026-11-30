use crate::{BucketOption, Category, Form, Served, Slot};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct HostedForm {
    pub serves: Served,
    pub credential: &'static [&'static [&'static str]],
    pub options: &'static [BucketOption],
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub const fn hosted(form: Form) -> HostedForm {
    match form {
        Form::CloudflareR2 =>
            HostedForm { serves: Served::Category(Category::ObjectStorage), credential: cloudflare::CREDENTIAL, options: &[BucketOption::Public, BucketOption::Expire, BucketOption::Lock] },
        Form::DopplerProject => HostedForm { serves: Served::Slot(Slot::SecretStore), credential: doppler::CREDENTIAL, options: &[] },
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

pub mod backblaze;
pub mod cloudflare;
pub mod digitalocean;
pub mod doppler;
pub mod tailscale;
