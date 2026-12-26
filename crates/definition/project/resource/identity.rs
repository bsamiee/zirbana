use crate::route::RoutePath;
use crate::schema::{Annotation, record};

// --- [TYPES] ---------------------------------------------------------------------------

#[record(Default, PartialOrd, Ord)]
#[schemars(description = "Identity provider registration for an app.")]
pub struct Identity {
    #[schemars(description = "Sign-in callback path. Apps with a process register a confidential client. Static file apps register a public client using PKCE.")]
    #[schemars(transform = Annotation::Inferred)]
    pub callback: Option<RoutePath> = None,
}
