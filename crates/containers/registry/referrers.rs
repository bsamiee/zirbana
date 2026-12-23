use oci_client::manifest::OciImageIndex;
use oci_spec::distribution::Reference;

use crate::client::Client;
use crate::errors::RegistryError;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Client {
    pub async fn referrers(&self, reference: &Reference, artifact_type: Option<&str>) -> Result<OciImageIndex, RegistryError> {
        self.read(reference, async |client, auth| {
            client.store_auth_if_needed(reference.resolve_registry(), auth).await;
            client.pull_referrers(reference, artifact_type).await
        })
        .await
    }
}
