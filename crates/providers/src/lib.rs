use zirbana_types::{Category, Form};

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub const fn category(vendor: Form) -> Option<Category> {
    match vendor {
        Form::CloudflareR2 => Some(Category::ObjectStorage),
        Form::DopplerProject => None,
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

pub mod backblaze;
pub mod cloudflare;
pub mod digitalocean;
pub mod doppler;
pub mod tailscale;
