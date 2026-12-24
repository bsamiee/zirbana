use core::num::NonZero;

use jiff::Timestamp;
use zirbana::hosting::HostedService;
use zirbana::provider::digitalocean::Postgres;
use zirbana_managed_databases::offers::{Offer, OfferProvider, aws, azure, digitalocean, google};
use zirbana_managed_databases::servers;

use super::{AccountError, Accounts};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Accounts {
    pub(crate) async fn database_offer(&self, offering: &HostedService, major: Option<NonZero<u16>>, at: Timestamp) -> Result<Option<Offer>, AccountError> {
        let accounts = self.scope(offering.credential_scope());
        let (offers, size): (Box<dyn OfferProvider>, _) = match offering {
            HostedService::AwsRds(spec) => (Box::new(aws::Offers { config: accounts.aws(&spec.region, offering).await? }), &spec.class),
            HostedService::AzurePostgres(spec) =>
                (Box::new(azure::Offers { client: accounts.azure(offering)?, subscription: spec.subscription.clone(), region: spec.region.clone(), tier: spec.tier.clone() }), &spec.size),
            HostedService::GoogleCloudSql(spec) => (Box::new(google::Offers { client: accounts.google(offering)?, project: spec.project.clone(), region: spec.region.clone() }), &spec.tier),
            HostedService::DigitaloceanPostgres(spec) => (Box::new(digitalocean::Offers { client: accounts.digitalocean(offering)?, region: spec.region.clone(), at }), &spec.size),
            HostedService::AwsObjectStorage(_) | HostedService::DigitaloceanSpaces(_) | HostedService::CloudflareR2 {} | HostedService::DopplerProject {} => return Ok(None),
        };
        Ok(offers.read(size, major).await.map(Some)?)
    }

    pub(crate) fn database_servers(&self, name: &str, spec: &Postgres) -> Result<servers::digitalocean::Servers, AccountError> {
        Ok(servers::digitalocean::Servers { client: self.scope(spec.credential.as_ref()).digitalocean(name)?, region: spec.region.clone() })
    }
}
