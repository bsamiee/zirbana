//! Tailscale: the tailnet machines join, which its credential owns.

/// Each set of variables Tailscale's provider reads a credential a person pastes from, either one serving.
///
/// An API key, or an OAuth client with its secret (`terraform-provider-tailscale@v0.30.0`, `tailscale/provider_framework.go:118-145`); its sets
/// of a workload identity are CI's, at phase 08.
pub const CREDENTIAL: &[&[&str]] = &[&["TAILSCALE_API_KEY"], &["TAILSCALE_OAUTH_CLIENT_ID", "TAILSCALE_OAUTH_CLIENT_SECRET"]];
