use zirbana_types::{Category, Form, Served, Slot};

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub const fn serves(form: Form) -> Served {
    match form {
        Form::CloudflareR2 => Served::Category(Category::ObjectStorage),
        Form::DopplerProject => Served::Slot(Slot::SecretStore),
    }
}

#[must_use]
pub const fn credential(form: Form) -> &'static [&'static [&'static str]] {
    match form {
        Form::CloudflareR2 => cloudflare::CREDENTIAL,
        Form::DopplerProject => doppler::CREDENTIAL,
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

pub mod backblaze;
pub mod cloudflare;
pub mod digitalocean;
pub mod doppler;
pub mod tailscale;
