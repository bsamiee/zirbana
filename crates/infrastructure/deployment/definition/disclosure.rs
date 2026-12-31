use core::ptr::NonNull;

use secrecy::SecretBox;
use secrecy::zeroize::Zeroize;
use serde::{Deserialize, Serialize};
use url::Url;
use zirbana::names::{Endpoint, HttpsEndpoint, PrivateText, redacted_url};
use zirbana::provider::DatabaseUrl;
use zirbana::reference::{Rewrite, Rewriter};
use zirbana::values::Expression;
use zirbana_accounts::ProviderError;
use zirbana_docker::DockerError;
use zirbana_machine::MachineError;
use zirbana_placement::PlanError;
use zirbana_postgres::PostgresError;
use zirbana_telemetry::export::DeliveryError;
use zirbana_telemetry::prometheus::ScrapeError;
use zirbana_valkey::ValkeyError;

use crate::DeploymentError;
use crate::accounts::AccountError;
use crate::clusters::namespaces::Contents;
use crate::machines::configuration::HostSettings;
use crate::machines::filesystems::hosted::Observed;
use crate::network::meshes::DeclaredMesh;
use crate::state::Snapshot;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REPORTS]

pub auto trait Printable {}

impl<T: Printable + ?Sized> Printable for NonNull<T> {}

impl<Secret: Zeroize + ?Sized> !Printable for SecretBox<Secret> {}

impl !Printable for DatabaseUrl {}

impl !Printable for Endpoint {}

impl !Printable for HttpsEndpoint {}

impl !Printable for Expression {}

impl !Printable for PrivateText {}

macro_rules! printed_as_errors {
    ($($error:ty),+ $(,)?) => { $(impl Printable for $error {})+ };
}

printed_as_errors! { AccountError, DeliveryError, DeploymentError, DockerError, MachineError, PlanError, PostgresError, ProviderError, ScrapeError, ValkeyError }

#[derive(derive_more::Debug, Default)]
#[debug("Kept")]
pub struct Kept<T>(pub T);

impl<T> Printable for Kept<T> {}

impl Printable for Contents {}

impl Printable for DeclaredMesh {}

impl Printable for HostSettings {}

impl Printable for Observed {}

impl Printable for zirbana_service_manager::Observation {}

// --- [DISCLOSURE]

#[diagnostic::on_unimplemented(message = "`{Self}` holds a secret, which a report never shows", note = "implement `Disclose` for the record that holds it, and leave the secret out there")]
pub auto trait Disclosable {}

impl<T: Disclosable + ?Sized> Disclosable for NonNull<T> {}

impl<Secret: Zeroize + ?Sized> !Disclosable for SecretBox<Secret> {}

pub trait Disclose {
    fn disclosed(self) -> Self;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Deref, derive_more::Display, schemars::JsonSchema)]
#[serde(from = "T", bound(deserialize = "Withheld<T>: From<T>, T: Deserialize<'de>"))]
pub struct Withheld<T>(T);

impl<T> Printable for Withheld<T> {}

impl<T: Rewrite + Disclosable> From<T> for Withheld<T> {
    fn from(value: T) -> Self { Self(disclosed(value)) }
}

impl From<Snapshot> for Withheld<Snapshot> {
    fn from(state: Snapshot) -> Self { Self(state.disclosed()) }
}

#[derive(Debug)]
pub(crate) struct Disclosure;

impl Rewriter for Disclosure {
    fn text(&mut self, text: String) -> String {
        let is_private = |url: &Url| url.password().is_some() || url.query().is_some() || !url.username().is_empty() && matches!(url.scheme(), "http" | "https");
        Url::parse(&text).ok().filter(|url| url.has_host() && is_private(url)).map_or(text, |url| redacted_url(&url).into())
    }

    fn url(&mut self, url: Url) -> Url { redacted_url(&url) }

    fn private(&mut self, _: String) -> String { "<withheld>".to_owned() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn disclosed<Owner, T: Rewrite<Owner> + Disclosable>(value: T) -> T { value.rewritten(&mut Disclosure) }
