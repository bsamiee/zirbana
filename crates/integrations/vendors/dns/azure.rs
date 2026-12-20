use std::collections::BTreeSet;
use azure_core::http::headers::{CONTENT_TYPE, ETAG, HeaderName, IF_MATCH};
use azure_core::http::{Method, Request, Url};
use azure_mgmt_dns::package_2023_07_preview::models::zone_properties::ZoneType;
use azure_mgmt_dns::package_2023_07_preview::models::{ARecord, AaaaRecord, CnameRecord, RecordSet, RecordSetListResult, RecordSetProperties, Resource, TxtRecord, Zone, ZoneProperties};
use futures::{TryStreamExt, stream};
use hickory_resolver::proto::rr::rdata::TXT;
use uuid::Uuid;
use zirbana_document::dns::AzureDnsZone;
use crate::azure::ResourceManager;
use crate::error::VendorsError;
use super::records::{Entry, Live, read_set, relevant, sequence, supported};
use super::zones::Located;
use super::{Authority, ChangeId, Concurrency, Edit, LookupError, Name, Observation, RData, RecordError, RecordKey, RecordType, Ttl, Visibility, absolute, confirmed, failed, observed, relative};

pub(super) struct Azure {
    manager: ResourceManager,
    endpoint: Url,
    apex: Name,
}

pub(super) async fn azure(zone: &AzureDnsZone, manager: &ResourceManager) -> Result<(Observation, Azure), LookupError> {
    let endpoint = azure_endpoint(zone)?;
    let found: Zone = manager.get(endpoint.clone()).await?;
    let observation = azure_observation(zone, &endpoint, &found)?;
    let apex = absolute(zone.id.domain.as_ref()).map_err(failed(&zone.id, "read the Azure DNS domain"))?;
    Ok((observation, Azure { manager: manager.clone(), endpoint, apex }))
}

fn azure_endpoint(zone: &AzureDnsZone) -> Result<Url, VendorsError> {
    crate::azure::resource(&zone.subscription, &["resourceGroups", &zone.resource_group, "providers", "Microsoft.Network", "dnsZones", zone.id.domain.as_ref()], "2023-07-01-preview")
}

fn azure_observation(zone: &AzureDnsZone, endpoint: &Url, found: &Zone) -> Result<Observation, LookupError> {
    const PROVIDER: &str = "Azure DNS";
    let expected = endpoint.path();
    let missing = |field| LookupError::Unreported { provider: PROVIDER, zone: zone.id.clone(), field };
    let resource = found.resource.id.as_ref().ok_or_else(|| missing("resource ID"))?;
    confirmed(&zone.id, PROVIDER, found.resource.name.as_deref().ok_or_else(|| missing("zone name"))?)?;
    resource.eq_ignore_ascii_case(expected).then_some(()).ok_or_else(|| LookupError::Locator { provider: PROVIDER, zone: zone.id.clone(), expected: expected.to_owned(), actual: resource.clone() })?;
    let properties = found.properties.as_ref().ok_or_else(|| missing("zone properties"))?;
    let visibility = properties.zone_type.as_ref().map(|kind| match kind {
        ZoneType::Public => Visibility::Public,
        ZoneType::Private => Visibility::Private,
    });
    Ok(observed(&zone.id, Authority::Azure { resource: resource.clone() }, visibility, &properties.name_servers))
}

pub(super) async fn locate_azure(zone: &AzureDnsZone, manager: &ResourceManager) -> Result<Option<Located>, RecordError> {
    let endpoint = azure_endpoint(zone)?;
    match manager.send(Request::new(endpoint.clone(), Method::Get)).await {
        Ok(found) => {
            let found = zirbana_document::wire::read::<Zone>(found.body().as_ref()).map_err(|source| super::records::failed("decode the observed Azure DNS zone", source))?;
            let observation = azure_observation(zone, &endpoint, &found)?;
            (observation.visibility == Some(Visibility::Public)).then_some(()).ok_or_else(|| RecordError::OccupiedZone(zone.id.clone()))?;
            let operation = found.resource.tags.as_ref().and_then(|tags| tags.get("operation")).and_then(serde_json::Value::as_str).and_then(|operation| operation.parse().ok());
            Ok(Some(Located { zone: zirbana_document::dns::Zone::Azure(zone.clone()), observation, operation }))
        }
        Err(source) if source.http_status() == Some(azure_core::http::StatusCode::NotFound) => Ok(None),
        Err(source) => Err(super::records::failed("find the public Azure DNS zone", source)),
    }
}

pub(super) async fn create_azure(zone: &AzureDnsZone, manager: &ResourceManager, operation: Uuid) -> Result<(zirbana_document::dns::Zone, Observation), RecordError> {
    let endpoint = azure_endpoint(zone)?;
    let mut request = Request::new(endpoint.clone(), Method::Put);
    let mut body = Zone::new(Resource::new("global".to_owned()));
    body.resource.tags = Some(serde_json::json!({ "operation": operation }));
    body.properties = Some(ZoneProperties { zone_type: Some(ZoneType::Public), ..ZoneProperties::default() });
    request.insert_header(CONTENT_TYPE, "application/json");
    request.insert_header(HeaderName::from_static("if-none-match"), "*");
    request.set_body(serde_json::to_vec(&body).map_err(|source| super::records::failed("encode the Azure DNS zone", source))?);
    let response = manager.send(request).await.map_err(|source| super::records::failed("create the public Azure DNS zone", source))?;
    let found = zirbana_document::wire::read::<Zone>(response.body().as_ref()).map_err(|source| super::records::failed("decode the created Azure DNS zone", source))?;
    Ok((zirbana_document::dns::Zone::Azure(zone.clone()), azure_observation(zone, &endpoint, &found)?))
}

impl Azure {
    fn address(&self, segments: &[&str]) -> Result<Url, RecordError> {
        let mut endpoint = self.endpoint.clone();
        endpoint.path_segments_mut().map_err(|()| super::records::failed("address the Azure DNS record set", "invalid resource URL"))?.extend(segments);
        Ok(endpoint)
    }

    fn request(&self, edit: &Edit, current: Option<&RecordSet>, owner: &str) -> Result<(RecordKey, Request, Option<String>), RecordError> {
        let key = edit.key();
        let relative = relative(&key.name, &self.apex).map_err(|source| super::records::failed("form an Azure DNS record name", source))?;
        let endpoint = self.address(&[key.kind.into(), &relative])?;
        let etag = current.map(|row| row.etag.clone().ok_or_else(|| RecordError::Missing(key.clone()))).transpose()?;
        let desired = edit.desired();
        let mut request = Request::new(
            endpoint,
            match desired {
                Some(_) => Method::Put,
                None => Method::Delete,
            },
        );
        match &etag {
            Some(revision) => request.insert_header(IF_MATCH, revision.clone()),
            None => request.insert_header(HeaderName::from_static("if-none-match"), "*"),
        }
        if let Some(set) = desired {
            let Ttl::Seconds(ttl) = set.ttl() else { return Err(RecordError::UnsupportedRecord(key.clone())) };
            let mut metadata = current.and_then(|row| row.properties.as_ref()).and_then(|properties| properties.metadata.as_ref()).and_then(serde_json::Value::as_object).cloned().unwrap_or_default();
            if key.kind != RecordType::TXT || current.is_none() {
                metadata.insert("owner".to_owned(), owner.into());
            }
            let properties = RecordSetProperties { ttl: Some(ttl.into()), metadata: Some(metadata.into()), ..RecordSetProperties::default() };
            let properties = set.values().iter().try_fold(properties, |mut properties, data| {
                match data {
                    RData::A(address) => properties.a_records.push(ARecord { ipv4_address: Some(address.0.to_string()) }),
                    RData::AAAA(address) => properties.aaaa_records.push(AaaaRecord { ipv6_address: Some(address.0.to_string()) }),
                    RData::CNAME(target) => properties.cname_record = Some(CnameRecord { cname: Some(target.0.to_ascii()) }),
                    RData::TXT(parts) => {
                        let strings = parts
                            .txt_data
                            .iter()
                            .map(|part| String::from_utf8(part.to_vec()))
                            .collect::<Result<_, _>>()
                            .map_err(|source| super::records::failed("encode Azure DNS TXT strings", source))?;
                        properties.txt_records.push(TxtRecord { value: strings });
                    }
                    _ => return Err(RecordError::UnsupportedRecord(key.clone())),
                }
                Ok::<_, RecordError>(properties)
            })?;
            request.insert_header(CONTENT_TYPE, "application/json");
            request
                .set_body(serde_json::to_vec(&RecordSet { properties: Some(properties), ..RecordSet::default() }).map_err(|source| super::records::failed("encode the Azure DNS record set", source))?);
        }
        Ok((key.clone(), request, etag))
    }
}

impl super::Driver for Azure {
    type Native = RecordSet;
    const CONCURRENCY: Concurrency = Concurrency::ConditionalRecordSet;

    async fn records(&self, keys: &BTreeSet<RecordKey>) -> Result<Vec<Live<Self::Native>>, RecordError> {
        let endpoint = self.address(&["recordsets"])?;
        self.manager
            .list::<RecordSetListResult>(endpoint, |page| page.next_link.take())
            .map_ok(|page| stream::iter(page.value.into_iter().map(Ok::<_, VendorsError>)))
            .try_flatten()
            .map_err(RecordError::from)
            .try_filter_map(async move |row| {
                let properties = row.properties.as_ref().ok_or_else(|| super::records::failed("decode an Azure DNS record set", "missing properties"))?;
                let kind = row.type_.as_deref().and_then(|kind| kind.rsplit('/').next()).ok_or_else(|| super::records::failed("decode an Azure DNS record set", "missing record type"))?;
                let name = properties
                    .fqdn
                    .as_deref()
                    .map(absolute)
                    .or_else(|| {
                        row.name.as_deref().map(|name| match name {
                            "@" => Ok(self.apex.clone()),
                            name => Name::parse(name, Some(&self.apex)),
                        })
                    })
                    .ok_or_else(|| super::records::failed("decode an Azure DNS record set", "missing record name"))?
                    .map_err(|source| super::records::failed("decode an Azure DNS record set name", source))?;
                let key = RecordKey { name, kind: kind.parse().unwrap_or(RecordType::Unknown(0)) };
                let value = || {
                    let ttl = properties.ttl.and_then(|ttl| u32::try_from(ttl).ok()).ok_or_else(|| RecordError::Missing(key.clone()))?;
                    let ttl = Ttl::Seconds(ttl);
                    match key.kind {
                        RecordType::A => read_set(&key, ttl, false, properties.a_records.iter().filter_map(|value| value.ipv4_address.as_deref()), false),
                        RecordType::AAAA => read_set(&key, ttl, false, properties.aaaa_records.iter().filter_map(|value| value.ipv6_address.as_deref()), false),
                        RecordType::CNAME => read_set(&key, ttl, false, properties.cname_record.iter().filter_map(|value| value.cname.as_deref()), false),
                        RecordType::TXT => {
                            let records = properties
                                .txt_records
                                .iter()
                                .map(|record| TXT::try_new(record.value.iter().map(|part| part.as_bytes())).map(RData::TXT))
                                .collect::<Result<Vec<_>, _>>()
                                .map_err(|source| super::records::failed("decode Azure DNS TXT strings", source))?;
                            super::RecordSet::new(key.name.clone(), ttl, records)
                        }
                        _ => Err(RecordError::UnsupportedRecord(key.clone())),
                    }
                };
                match relevant(&key, keys) {
                    false => Ok(None),
                    true => {
                        let value = (supported(key.kind) && properties.target_resource.is_none() && properties.traffic_management_profile.is_none()).then(value).transpose()?;
                        let owner = properties.metadata.as_ref().and_then(|metadata| metadata.get("owner")).and_then(serde_json::Value::as_str).map(str::to_owned);
                        let revision = row.etag.clone();
                        Ok(Some(Live { entry: Entry { key, value, owner, revision }, native: row }))
                    }
                }
            })
            .try_collect()
            .await
    }

    async fn change(&self, edits: &[Edit], live: Vec<Live<Self::Native>>, owner: &str) -> Result<Vec<ChangeId>, RecordError> {
        let requests = edits
            .iter()
            .filter(|edit| matches!(edit, Edit::Retire(_)))
            .chain(edits.iter().filter(|edit| !matches!(edit, Edit::Retire(_))))
            .map(|edit| self.request(edit, live.iter().find(|row| &row.entry.key == edit.key()).map(|row| &row.native), owner))
            .collect::<Result<Vec<_>, _>>()?;
        sequence(requests, async |(key, request, prior)| {
            let resource = request.url().path().to_owned();
            let response = self.manager.send(request).await.map_err(|source| match source.http_status() {
                Some(azure_core::http::StatusCode::PreconditionFailed) => RecordError::Stale(key),
                _ => super::records::failed("change an Azure DNS record set", source),
            })?;
            let etag = response.headers().get_optional_str(&ETAG).map(str::to_owned).or(prior);
            Ok(ChangeId::Azure { resource, etag })
        })
        .await
    }
}
