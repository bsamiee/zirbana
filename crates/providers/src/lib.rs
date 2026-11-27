use zirbana_types::{Category, Vendor};

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub const fn category(vendor: Vendor) -> Option<Category> {
    match vendor {
        Vendor::Cloudflare => Some(Category::ObjectStorage),
        Vendor::Doppler => None,
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

pub mod backblaze;
pub mod cloudflare;
pub mod digitalocean;
pub mod doppler;
pub mod tailscale;
