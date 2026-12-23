use core::num::NonZero;

use jiff::Timestamp;
use zirbana::provider::digitalocean::Postgres;
use zirbana::service::Form;
use zirbana_managed_databases::offers::{Offer, Offers, aws, azure, digitalocean, google};
use zirbana_managed_databases::servers;

use super::{AccountError, Accounts};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Accounts {
    pub async fn database_offer(&self, form: &Form, major: Option<NonZero<u16>>, at: Timestamp) -> Result<Option<Offer>, AccountError> {
        let accounts = self.scope(form.credential_scope());
        let (offers, size) = match form {
            Form::AwsRds(spec) => (Offers::Aws(Box::new(aws::Offers { config: accounts.aws(&spec.region, form).await? })), &spec.class),
            Form::AzurePostgres(spec) => {
                let offers = azure::Offers { client: accounts.azure(form)?, subscription: spec.subscription.clone(), region: spec.region.clone(), tier: spec.tier.clone() };
                (Offers::Azure(offers), &spec.size)
            }
            Form::GoogleCloudSql(spec) => (Offers::Google(google::Offers { client: accounts.google(form)?, project: spec.project.clone(), region: spec.region.clone() }), &spec.tier),
            Form::DigitaloceanPostgres(spec) => (Offers::Digitalocean(digitalocean::Offers { client: accounts.digitalocean(form)?, region: spec.region.clone(), at }), &spec.size),
            Form::AwsObjectStorage(_) | Form::DigitaloceanSpaces(_) | Form::CloudflareR2 | Form::DopplerProject => return Ok(None),
        };
        Ok(offers.read(size, major).await.map(Some)?)
    }

    pub(crate) fn database_servers(&self, name: &str, spec: &Postgres) -> Result<servers::digitalocean::Servers, AccountError> {
        Ok(servers::digitalocean::Servers { client: self.scope(spec.credential.as_ref()).digitalocean(name)?, region: spec.region.clone() })
    }
}
