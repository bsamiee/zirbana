use async_trait::async_trait;
use aws_sdk_ec2::Client;
use aws_sdk_ec2::config::Builder;
use aws_sdk_ec2::types::{Filter, ResourceType, Tag, TagSpecification};
use aws_types::SdkConfig;
use futures::stream::BoxStream;
use futures::{StreamExt, TryFutureExt, TryStreamExt, stream};
use uuid::Uuid;

use crate::aws::{Account, home_region, read_error, write_error};
use crate::aws_sdk::ThrottledAlone;
use crate::errors::ProviderError;
use crate::provider::{Operation, Provider, Replay, Submission};
use crate::resource::{Discovery, Location, Lookup, Observation, Owner};
use crate::supplier::{Resource, Scope, Supplier};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Aws;

// --- [TYPES] ---------------------------------------------------------------------------

impl Account {
    #[must_use]
    pub fn writer(&self, location: &Location) -> Client { Client::from_conf(Builder::from(&self.at(location)).retry_classifier(ThrottledAlone).build()) }

    pub fn regional<'scope, Row: Send + 'scope>(
        &'scope self,
        list: impl Fn(SdkConfig) -> BoxStream<'scope, Result<Row, ProviderError>> + Send + 'scope,
    ) -> BoxStream<'scope, Result<(String, Row), ProviderError>> {
        let within = move |region: String| {
            let rows = list(self.at(&Location { region: Some(region.clone()), zone: None })).map_err(ProviderError::unread(region.clone()));
            rows.map_ok(move |row| (region.clone(), row))
        };
        self.regions().map_ok(|regions| stream::iter(regions).map(Ok)).try_flatten_stream().map_ok(within).try_flatten_unordered(None).boxed()
    }

    pub fn discover<'scope, T: Send + 'scope>(&'scope self, list: impl Fn(SdkConfig) -> Discovery<'scope, T> + Send + 'scope) -> Discovery<'scope, T> {
        self.regional(list).map_ok(|(region, found)| Observation { location: Location { region: Some(region), ..found.location }, ..found }).boxed()
    }

    pub async fn tag<T: Sync>(&self, found: &Observation<T>, owner: Uuid) -> Result<(), ProviderError> {
        let call = self.writer(&found.location).create_tags().resources(&found.identity.id).tags(tag(Owner::KEY, owner));
        call.send().await.map(drop).map_err(write_error("tag the EC2 resource with its owner"))
    }

    async fn regions(&self) -> Result<Vec<String>, ProviderError> {
        match &self.location().region {
            Some(region) => Ok(vec![region.clone()]),
            None => {
                let home = home_region(self.config().region().map_or("", AsRef::as_ref)).to_owned();
                let answer = Client::new(&self.at(&Location { region: Some(home), zone: None })).describe_regions().send().await.map_err(read_error("list the account's regions"))?;
                Ok(answer.regions.into_iter().flatten().filter_map(|region| region.region_name).collect())
            }
        }
    }
}

#[async_trait]
pub trait Kind: Resource {
    const FILTER: &'static str;
    const REPLAY: Replay = Replay::Mark;
    const MARKS: bool = true;

    fn list(account: &Account, client: Client, filters: Option<Vec<Filter>>) -> Discovery<'_, Self>;

    async fn recover(account: &Account, _: &Self::Request<'_>, owner: Uuid) -> Result<Option<Observation<Self>>, ProviderError> { account.find(Lookup::Owner(owner)).await }

    async fn create(_: &Account, _: &Client, _: Self::Request<'_>, owner: Uuid) -> Result<Option<String>, ProviderError> { Err(PROVIDER.uncreatable(owner)) }

    async fn apply(_: &Account, _: &Client, found: &Observation<Self>, _: &Self::Change<'_>) -> Result<(), ProviderError> { Err(PROVIDER.unchangeable(&found.identity.id)) }

    async fn delete(account: &Account, client: &Client, found: &Observation<Self>) -> Result<(), ProviderError>;
}

#[async_trait]
impl<T: Kind> Supplier<T> for Account {
    fn list(&self) -> Discovery<'_, T> { observations(self, None) }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<T>>, ProviderError> { lookup.select(PROVIDER, observations(self, Some(lookup))).await }

    async fn recover(&self, request: &T::Request<'_>, owner: Uuid) -> Result<Option<Observation<T>>, ProviderError> { T::recover(self, request, owner).await }

    fn replay(&self) -> Replay { T::REPLAY }

    fn marks(&self) -> bool { T::MARKS }

    async fn create(&self, request: T::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let created = T::create(self, &self.writer(self.location()), request, owner).await?;
        created.map(|id| Submission::new(id, None)).ok_or_else(|| ProviderError::incomplete(PROVIDER, format_args!("the resource created for {owner}")).unconfirmed())
    }

    async fn mark(&self, found: &Observation<T>, owner: Uuid) -> Result<Option<Operation>, ProviderError> { self.tag(found, owner).await.map(|()| None) }

    async fn apply(&self, found: &Observation<T>, change: &T::Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        T::apply(self, &self.writer(&found.location), found, change).await.map(|()| None)
    }

    async fn delete(&self, found: &Observation<T>, _: Uuid) -> Result<Option<Operation>, ProviderError> { T::delete(self, &self.writer(&found.location), found).await.map(|()| None) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn observations<'scope, T: Kind>(account: &'scope Account, lookup: Option<Lookup<'_>>) -> Discovery<'scope, T> {
    let filters = lookup.map(|lookup| vec![selection(T::FILTER, lookup)]);
    account.discover(move |config| T::list(account, Client::new(&config), filters.clone()))
}

pub fn observation<T>(id: Option<&str>, tags: &[Tag], ready: bool, observed: T) -> Result<Observation<T>, ProviderError> {
    let id = id.ok_or_else(|| ProviderError::incomplete(PROVIDER, "an EC2 resource"))?;
    let name = marks(tags).find(|(key, name)| *key == "Name" && !name.is_empty()).map(|(_, name)| name.to_owned());
    Ok(Observation { name, ..Observation::new(id, id, owner(tags), ready, observed) })
}

fn marks(tags: &[Tag]) -> impl Iterator<Item = (&str, &str)> { tags.iter().filter_map(|tag| tag.key().zip(tag.value())) }

#[must_use]
pub fn owner(tags: &[Tag]) -> Option<Owner> { Owner::among(marks(tags)) }

pub fn filter(name: &str, value: impl Into<String>) -> Filter { Filter::builder().name(name).values(value).build() }

#[must_use]
pub fn selection(name: &str, lookup: Lookup<'_>) -> Filter {
    match lookup {
        Lookup::Id(id) => filter(name, id),
        Lookup::Owner(owner) => filter(&format!("tag:{}", Owner::KEY), owner),
    }
}

pub fn tag(key: &str, value: impl Into<String>) -> Tag { Tag::builder().key(key).value(value).build() }

#[must_use]
pub fn owner_tags(resource: ResourceType, owner: Uuid) -> TagSpecification { TagSpecification::builder().resource_type(resource).tags(tag(Owner::KEY, owner)).build() }
