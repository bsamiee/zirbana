use core::num::NonZero;

use jiff::Timestamp;
use zirbana::hosting::HostedService;
use zirbana::provider::digitalocean::Postgres;
use zirbana_accounts::{Location, aws, azure, digitalocean, google};
use zirbana_managed_databases::offers::{Catalog, Offer, Terms};
use zirbana_managed_databases::servers::Engine;

use super::{AccountError, Accounts};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Accounts {
    pub(crate) async fn database_offer(&self, offering: &HostedService, major: Option<NonZero<u16>>, at: Timestamp) -> Result<Option<Offer>, AccountError> {
        let accounts = self.scope(offering.credential_scope());
        let place = |region: &String| Location { region: Some(region.clone()), zone: None };
        let (catalog, size, tier): (Box<dyn Catalog>, _, _) = match offering {
            HostedService::AwsRds(spec) => (Box::new(aws::Account::new(&accounts.aws(&spec.region, offering).await?, place(&spec.region))), &spec.class, None),
            HostedService::AzurePostgres(spec) => {
                let subscription = azure::Subscription { client: accounts.azure(offering)?, id: spec.subscription.clone(), group: None, location: place(&spec.region) };
                (Box::new(subscription), &spec.size, Some(spec.tier.as_str()))
            }
            HostedService::GoogleCloudSql(spec) => (Box::new(google::Project { client: accounts.google(offering)?, id: spec.project.clone(), location: place(&spec.region) }), &spec.tier, None),
            HostedService::DigitaloceanPostgres(spec) => (Box::new(accounts.database_account(offering, spec)?), &spec.size, None),
            HostedService::AwsObjectStorage(_) | HostedService::DigitaloceanSpaces(_) | HostedService::CloudflareR2 {} | HostedService::DopplerProject {} => return Ok(None),
        };
        Ok(catalog.offer(&Terms { engine: Engine::Postgres, size, tier, major, at }).await.map(Some)?)
    }

    pub(crate) fn database_account(&self, target: impl core::fmt::Display, spec: &Postgres) -> Result<digitalocean::Team, AccountError> {
        Ok(digitalocean::Team::new(self.scope(spec.credential.as_ref()).digitalocean(target)?, Some(spec.region.clone())))
    }
}
