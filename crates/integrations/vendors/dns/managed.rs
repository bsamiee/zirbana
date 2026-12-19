use aws_sdk_route53::Client;
use aws_sdk_route53::types::{DelegationSet, HostedZoneConfig};
use azure_mgmt_dns::package_2023_07_preview::models::Zone;
use azure_mgmt_dns::package_2023_07_preview::models::zone_properties::ZoneType;
use google_cloud_dns_v1::client::ManagedZones;
use google_cloud_dns_v1::model::managed_zone;
use zirbana_document::{AzureDnsZone, GoogleDnsZone, Route53Zone};

use crate::azure::ResourceManager;
use crate::dns::{Authority, LookupError, Observation, Visibility, confirmed, failed, observed};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn aws(zone: &Route53Zone, config: aws_types::SdkConfig) -> Result<Observation, LookupError> {
    fn identifier(text: &str) -> &str { text.strip_prefix("/hostedzone/").unwrap_or(text) }

    const PROVIDER: &str = "Route 53";
    let client = Client::new(&config);
    let expected = identifier(&zone.hosted_zone);
    let response = client.get_hosted_zone().id(expected).send().await.map_err(failed(&zone.id, "read the Route 53 hosted zone"))?;
    let found = response.hosted_zone().ok_or_else(|| LookupError::Unreported { provider: PROVIDER, zone: zone.id.clone(), field: "hosted zone" })?;
    confirmed(&zone.id, PROVIDER, found.name())?;
    let actual = identifier(found.id());
    (actual == expected).then_some(()).ok_or_else(|| LookupError::Locator { provider: PROVIDER, zone: zone.id.clone(), expected: expected.to_owned(), actual: actual.to_owned() })?;
    let delegation = response.delegation_set();
    let visibility = match (found.config().map(HostedZoneConfig::private_zone), delegation, response.vpcs()) {
        (Some(true), _, _) | (None, None, [_, ..]) => Some(Visibility::Private),
        (Some(false), _, _) | (None, Some(_), _) => Some(Visibility::Public),
        (None, None, []) => None,
    };
    let authority = Authority::Aws { zone: actual.to_owned() };
    let names = delegation.into_iter().flat_map(DelegationSet::name_servers);
    Ok(observed(&zone.id, authority, visibility, names))
}

pub(super) async fn google(zone: &GoogleDnsZone, credential: google_cloud_auth::credentials::Credentials) -> Result<Observation, LookupError> {
    const PROVIDER: &str = "Google Cloud DNS";
    let client = ManagedZones::builder().with_credentials(credential).build().await.map_err(failed(&zone.id, "open the Cloud DNS client"))?;
    let found = client.get().set_project(&zone.project).set_managed_zone(&zone.managed_zone).send().await.map_err(failed(&zone.id, "read the Cloud DNS managed zone"))?;
    let domain = found.dns_name.as_deref().ok_or_else(|| LookupError::Unreported { provider: PROVIDER, zone: zone.id.clone(), field: "DNS name" })?;
    confirmed(&zone.id, PROVIDER, domain)?;
    let id = found.id.map(|id| id.to_string());
    let scope = found.name.or_else(|| id.clone()).ok_or_else(|| LookupError::Unreported { provider: PROVIDER, zone: zone.id.clone(), field: "managed zone name or ID" })?;
    (scope == zone.managed_zone || id.as_deref() == Some(zone.managed_zone.as_str())).then_some(()).ok_or_else(|| LookupError::Locator {
        provider: PROVIDER,
        zone: zone.id.clone(),
        expected: zone.managed_zone.clone(),
        actual: scope.clone(),
    })?;
    let visibility = match found.visibility {
        Some(managed_zone::Visibility::Public) => Some(Visibility::Public),
        Some(managed_zone::Visibility::Private) => Some(Visibility::Private),
        _ => None,
    };
    let authority = Authority::Google { project: zone.project.clone(), zone: scope };
    Ok(observed(&zone.id, authority, visibility, found.name_servers))
}

pub(super) async fn azure(zone: &AzureDnsZone, manager: &ResourceManager) -> Result<Observation, LookupError> {
    const PROVIDER: &str = "Azure DNS";
    let path = ["resourceGroups", &zone.resource_group, "providers", "Microsoft.Network", "dnsZones", zone.id.domain.as_ref()];
    let endpoint = crate::azure::resource(&zone.subscription, &path, "2023-07-01-preview")?;
    let expected = endpoint.path().to_owned();
    let found: Zone = manager.get(endpoint).await?;
    let missing = |field| LookupError::Unreported { provider: PROVIDER, zone: zone.id.clone(), field };
    let resource = found.resource.id.ok_or_else(|| missing("resource ID"))?;
    confirmed(&zone.id, PROVIDER, &found.resource.name.ok_or_else(|| missing("zone name"))?)?;
    resource.eq_ignore_ascii_case(&expected).then_some(()).ok_or_else(|| LookupError::Locator { provider: PROVIDER, zone: zone.id.clone(), expected, actual: resource.clone() })?;
    let properties = found.properties.ok_or_else(|| missing("zone properties"))?;
    let visibility = properties.zone_type.map(|kind| match kind {
        ZoneType::Public => Visibility::Public,
        ZoneType::Private => Visibility::Private,
    });
    Ok(observed(&zone.id, Authority::Azure { resource }, visibility, properties.name_servers))
}
