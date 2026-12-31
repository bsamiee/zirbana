use core::iter;
use std::{collections::BTreeMap, sync::nonpoison::Mutex};

use async_trait::async_trait;
use http::{Request, StatusCode};
use hyper::body::Bytes;
use itertools::Itertools;
use serde_json::{Value, json};

use super::{Call, Objects, array, at, json_reply, merged, page, text};
use crate::proxy::{Cloud, Outcome, Reply, is_read, reply};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AwsProtocol {
    Ec2,
    Query,
}

impl AwsProtocol {
    pub fn failure(self, status: StatusCode, code: &str) -> Reply {
        let error = json!({ "Error": { "Code": code, "Message": code } });
        reply(status, match self {
            Self::Ec2 => element("Response", &json!({ "Errors": error })),
            Self::Query => element("ErrorResponse", &error),
        })
    }

    fn answer(self, action: &str, content: &Value) -> Reply {
        let name = format!("{action}Response");
        reply(StatusCode::OK, match self {
            Self::Ec2 => element(&name, content),
            Self::Query => element(&name, &json!({ (format!("{action}Result")): content })),
        })
    }
}

// --- [MOTO]

#[derive(Debug)]
pub struct Moto {
    address: String,
    protocol: AwsProtocol,
    tokens: Mutex<BTreeMap<String, Bytes>>,
}

impl Moto {
    pub fn ec2(address: String) -> Self { Self { address, protocol: AwsProtocol::Ec2, tokens: Mutex::default() } }

    pub fn enveloped(address: String) -> Self { Self { protocol: AwsProtocol::Query, ..Self::ec2(address) } }
}

#[async_trait]
impl Cloud for Moto {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let (head, body) = request.into_parts();
        let mut form = str::from_utf8(&body).unwrap_or_default().split('&');
        let token = form.next().zip(form.find(|field| field.starts_with("ClientToken="))).map(|(action, token)| format!("{action}&{token}"));
        if let Some(answered) = token.as_ref().and_then(|token| self.tokens.lock().get(token).cloned()) {
            return reply(StatusCode::OK, answered);
        }
        match reqwest::Client::new().request(head.method, format!("{}{}", self.address, head.uri)).headers(head.headers).body(body).send().await {
            Err(error) => reply(StatusCode::BAD_GATEWAY, error.to_string()),
            Ok(answer) => {
                let status = answer.status();
                let answered = Bytes::from(answer.text().await.unwrap_or_default().replace("{'State': 'associated'}", "associated"));
                self.tokens.lock().extend(token.filter(|_| status.is_success()).map(|token| (token, answered.clone())));
                reply(status, answered)
            }
        }
    }

    async fn reset(&self) -> Outcome {
        self.tokens.lock().clear();
        reqwest::Client::new().post(format!("{}/moto-api/reset", self.address)).send().await?.error_for_status().map(drop).map_err(Into::into)
    }

    fn is_near(&self) -> bool { false }

    fn refusal(&self, status: StatusCode) -> Reply {
        match status {
            StatusCode::TOO_MANY_REQUESTS => self.protocol.failure(StatusCode::SERVICE_UNAVAILABLE, "RequestLimitExceeded"),
            _ => self.protocol.failure(status, "AccessDenied"),
        }
    }

    fn writes(&self, request: &Request<Bytes>) -> bool { !is_read(request) && !request.uri().path().ends_with("/tags/hostedzone") }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Objects {
    pub fn publish_product(&mut self, service: &str, attributes: &Value, unit: &str, tiers: &[(u32, &str)]) {
        let ends = tiers.iter().skip(1).map(|(start, _)| start.to_string()).chain(["Inf".to_owned()]);
        let dimensions = iter::zip(tiers, ends).map(|((start, price), end)| {
            let price = json!({ "USD": price });
            let rate = json!({ "rateCode": unit, "description": unit, "beginRange": start.to_string(), "endRange": end, "unit": unit, "pricePerUnit": price, "appliesTo": [] });
            (start.to_string(), rate)
        });
        let terms = json!({ "OnDemand": { "term": { "priceDimensions": dimensions.collect::<Value>(), "termAttributes": {} } } });
        let sku = format!("{:08}", self.next_id());
        self.insert(format!("products/{service}/{sku}"), json!({ "product": { "sku": sku, "attributes": attributes }, "terms": terms }));
    }

    pub fn publish_limit(&mut self, service: &str, name: &str, value: f64) {
        let number = self.next_id();
        self.insert(format!("quotas/{service}/{number:08}"), json!({ "ServiceCode": service, "QuotaCode": name, "QuotaName": name, "Value": value }));
    }
}

pub(super) fn answer(objects: &mut Objects, call: &Call) -> Reply {
    let (method, path) = call.route();
    let target = call.headers.get("x-amz-target").and_then(|target| target.to_str().ok()?.split_once('.'));
    match (method, path.as_slice(), target) {
        (_, _, Some((_, operation))) => read_document(objects, &call.body, operation),
        (_, ["2015-02-01", path @ ..], None) => manage_files(objects, call, path),
        ("GET", [""], None) => reply(StatusCode::OK, format!("{}\n", objects.template("checkip").and_then(Value::as_str).unwrap_or_default())),
        _ => {
            let protocol = if call.parameter("Version") == Some("2016-11-15") { AwsProtocol::Ec2 } else { AwsProtocol::Query };
            let (action, form) = (call.parameter("Action").unwrap_or_default(), nested(&call.query));
            let done = match action.strip_prefix("Describe") {
                Some(kind) => described(objects, kind, &form, protocol),
                None if action == "GetCallerIdentity" => Ok(objects.template(action).cloned().unwrap_or_default()),
                None => manage_database(objects, action, &form),
            };
            done.map_or_else(|code| protocol.failure(StatusCode::BAD_REQUEST, &code), |content| protocol.answer(action, &content))
        }
    }
}

// --- [DOCUMENTS]

fn read_document(objects: &Objects, body: &Value, operation: &str) -> Reply {
    let service = text(body, "/ServiceCode");
    match operation {
        "GetProducts" => {
            let filters = array(body, "/Filters");
            let is_asked = |product: &&Value| filters.iter().all(|filter| at(product, "/product/attributes").get(text(filter, "/Field")) == filter.get("Value"));
            let (products, next) = page(at(body, "/NextToken").as_str(), objects.page_size(100), objects.values(&format!("products/{service}")).filter(is_asked));
            let listed = products.into_iter().map(ToString::to_string).collect_vec();
            json_reply(StatusCode::OK, &json!({ "FormatVersion": "aws_v1", "PriceList": listed, "NextToken": next.map(|next| next.to_string()) }))
        }
        "ListServiceQuotas" | "ListAWSDefaultServiceQuotas" => json_reply(StatusCode::OK, &json!({ "Quotas": objects.values(&format!("quotas/{service}")).collect_vec() })),
        _ => json_reply(StatusCode::BAD_REQUEST, &json!({ "__type": "UnknownOperationException" })),
    }
}

// --- [DESCRIPTIONS]

fn described(objects: &Objects, kind: &str, form: &Value, protocol: AwsProtocol) -> Result<Value, String> {
    let item = kind.strip_suffix('s').unwrap_or(kind);
    let rows = objects.values(kind).filter(|held| is_selected(held, form)).collect_vec();
    let (is_lookup, missing) = match protocol {
        AwsProtocol::Ec2 => (form.as_object().into_iter().flatten().any(|(name, ids)| name.ends_with("Id") && ids.is_array()), format!("Invalid{item}ID.NotFound")),
        AwsProtocol::Query => (form.get(format!("{item}Identifier")).is_some(), format!("{item}NotFound")),
    };
    (!is_lookup || !rows.is_empty()).ok_or(missing)?;
    Ok(match (protocol, kind) {
        (AwsProtocol::Ec2, "Instances") => {
            let reservations = rows.iter().map(|instance| json!({ "instancesSet": { "item": [instance] } })).collect_vec();
            json!({ "reservationSet": { "item": reservations } })
        }
        (AwsProtocol::Ec2, _) => json!({ (set_name(kind)): { "item": rows } }),
        (AwsProtocol::Query, "EngineDefaultParameters") => json!({ "EngineDefaults": { "Parameters": { "Parameter": rows } } }),
        (AwsProtocol::Query, _) => json!({ (kind): { (item): rows } }),
    })
}

fn set_name(kind: &str) -> String {
    match kind {
        "Addresses" | "Images" | "InstanceStatus" => format!("{}Set", lowered(kind)),
        "AvailabilityZones" | "Regions" | "SecurityGroups" => format!("{}Info", lowered(kind.trim_end_matches('s'))),
        "VolumesModifications" => "volumeModificationSet".to_owned(),
        _ => format!("{}Set", lowered(kind.trim_end_matches('s'))),
    }
}

fn is_selected(held: &Value, form: &Value) -> bool {
    let is_stated = |(name, stated): (&String, &Value)| {
        let attribute = held.get(name).or_else(|| held.get(lowered(name)));
        attribute.is_none_or(|attribute| attribute == stated || stated.as_array().is_some_and(|values| values.contains(attribute)))
    };
    let is_matched = |filter: &Value| {
        let (name, values) = (text(filter, "/Name"), iter::chain(array(filter, "/Value"), array(filter, "/Values/Value")).filter_map(Value::as_str).collect_vec());
        let attribute = name.replace(['-', '.'], "");
        match name.strip_prefix("tag:") {
            Some(key) => array(held, "/tagSet/item").iter().any(|tag| tag["key"] == key && values.contains(&text(tag, "/value"))),
            None => leaves("", held).iter().any(|(path, leaf)| path.contains(&attribute) && values.contains(&leaf.as_str())),
        }
    };
    form.as_object().into_iter().flatten().all(is_stated) && ["/Filter", "/Filters/Filter"].into_iter().flat_map(|place| array(form, place)).all(is_matched)
}

fn leaves(path: &str, held: &Value) -> Vec<(String, String)> {
    match held {
        Value::Object(fields) => fields.iter().flat_map(|(name, field)| leaves(&[path, &name.to_ascii_lowercase()].concat(), field)).collect(),
        Value::Array(items) => items.iter().flat_map(|item| leaves(path, item)).collect(),
        Value::String(leaf) => vec![(path.to_owned(), leaf.clone())],
        leaf => vec![(path.to_owned(), leaf.to_string())],
    }
}

// --- [DATABASES]

fn manage_database(objects: &mut Objects, action: &str, form: &Value) -> Result<Value, String> {
    const MISSING: &str = "DBInstanceNotFound";
    let named = ["/DBInstanceIdentifier", "/TargetDBInstanceIdentifier"].into_iter().find_map(|field| at(form, field).as_str());
    let id = named.or_else(|| text(form, "/ResourceName").rsplit(':').next()).unwrap_or_default();
    let place = format!("DBInstances/{id}");
    match action {
        "CreateDBInstance" | "RestoreDBInstanceFromDBSnapshot" | "RestoreDBInstanceToPointInTime" => {
            (!objects.resources.contains_key(&place)).ok_or("DBInstanceAlreadyExists")?;
            let (resource, arn) = (format!("db-{}", objects.next_id()), format!("arn:aws:rds:us-east-1:123456789012:db:{id}"));
            objects.stock("DBInstances", &place, &merged(database_settings(form), &json!({ "DBInstanceIdentifier": id, "DbiResourceId": resource, "DBInstanceArn": arn })));
        }
        "ModifyDBInstance" => {
            objects.edit(&place, &database_settings(form)).ok_or(MISSING)?;
        }
        "AddTagsToResource" => {
            let tags = tagged(array(objects.get(&place).ok_or(MISSING)?, "/TagList/Tag"), array(form, "/Tags/Tag"));
            objects.edit(&place, &json!({ "TagList": { "Tag": tags } }));
        }
        "DeleteDBInstance" => {
            let held = objects.get(&place).cloned().ok_or(MISSING)?;
            let takes_snapshot = held["DBInstanceStatus"] == "available" && text(&held, "/ReadReplicaSourceDBInstanceIdentifier").is_empty();
            match (form["SkipFinalSnapshot"] == "true", at(form, "/FinalDBSnapshotIdentifier").as_str()) {
                (true, None) => (),
                (false, Some(copy)) if takes_snapshot => objects.stock("DBSnapshots", &format!("DBSnapshots/{copy}"), &json!({ "DBSnapshotIdentifier": copy, "DBInstanceIdentifier": id })),
                _ => return Err("InvalidParameterCombination".to_owned()),
            }
            if form["DeleteAutomatedBackups"] == "false" {
                let retained = json!({ "DBInstanceIdentifier": id, "DbiResourceId": held["DbiResourceId"], "Status": "retained" });
                objects.stock("DBInstanceAutomatedBackups", &format!("DBInstanceAutomatedBackups/{id}"), &retained);
            }
            objects.remove(&place);
            return Ok(json!({ "DBInstance": held }));
        }
        _ => return Err("InvalidAction".to_owned()),
    }
    Ok(json!({ "DBInstance": objects.get(&place) }))
}

fn database_settings(form: &Value) -> Value {
    let renamed: [(&str, &str, fn(&Value) -> Value); 6] = [
        ("DBParameterGroupName", "DBParameterGroups", |name| json!({ "DBParameterGroup": [{ "DBParameterGroupName": name }] })),
        ("DBSubnetGroupName", "DBSubnetGroup", |name| json!({ "DBSubnetGroupName": name })),
        ("EnableIAMDatabaseAuthentication", "IAMDatabaseAuthenticationEnabled", Value::clone),
        ("ManageMasterUserPassword", "MasterUserSecret", |is_managed| {
            let secret = json!({ "SecretArn": "arn:aws:secretsmanager:us-east-1:123456789012:secret:rds!db-1", "SecretStatus": "active" });
            if is_managed == "true" { secret } else { Value::Null }
        }),
        ("Tags", "TagList", Value::clone),
        ("VpcSecurityGroupIds", "VpcSecurityGroups", |groups| {
            let members = array(groups, "/VpcSecurityGroupId").iter().map(|id| json!({ "VpcSecurityGroupId": id, "Status": "active" }));
            json!({ "VpcSecurityGroupMembership": members.collect_vec() })
        }),
    ];
    let observed = renamed.into_iter().filter_map(|(stated, name, read)| Some((name.to_owned(), read(form.get(stated)?))));
    merged(form.clone(), &observed.collect())
}

// --- [FILES]

fn manage_files(objects: &mut Objects, call: &Call, path: &[&str]) -> Reply {
    let place = path.join("/");
    let refused = |status, code: &str| json_reply(status, &json!({ "__type": code }));
    let has = |objects: &Objects, kind: &str, fields: &[&str]| objects.values(kind).any(|held| fields.iter().all(|field| held[*field] == call.body[*field]));
    match (call.method.as_str(), path) {
        ("GET", [kind @ ("file-systems" | "mount-targets")]) => {
            let (list, id, missing) = match *kind {
                "file-systems" => ("FileSystems", "FileSystemId", "FileSystemNotFound"),
                _ => ("MountTargets", "MountTargetId", "MountTargetNotFound"),
            };
            let is_asked = |held: &&Value| ["CreationToken", "FileSystemId", "MountTargetId"].iter().all(|field| call.parameter(field).is_none_or(|stated| held[*field] == stated));
            let counted = |held: &Value| {
                let targets = objects.values("mount-targets").filter(|target| target["FileSystemId"] == held["FileSystemId"]).count();
                merged(held.clone(), &json!({ "NumberOfMountTargets": targets }))
            };
            let rows = objects.values(kind).filter(is_asked).map(counted).collect_vec();
            if rows.is_empty() && call.parameter(id).is_some() { refused(StatusCode::NOT_FOUND, missing) } else { json_reply(StatusCode::OK, &json!({ (list): rows })) }
        }
        ("GET", _) => match objects.get(&place) {
            None => refused(StatusCode::NOT_FOUND, "PolicyNotFound"),
            Some(held) => json_reply(if held["__type"].is_null() { StatusCode::OK } else { StatusCode::BAD_REQUEST }, held),
        },
        ("POST", ["file-systems"]) if has(objects, "file-systems", &["CreationToken"]) => refused(StatusCode::CONFLICT, "FileSystemAlreadyExists"),
        ("POST", ["file-systems"]) => {
            let id = format!("fs-{:017x}", objects.next_id());
            let made = objects.instantiate("file-systems", &merged(call.body.clone(), &json!({ "FileSystemId": id })));
            if call.body["Backup"].as_bool().unwrap_or(call.body["AvailabilityZoneName"].is_string()) {
                objects.insert(format!("file-systems/{id}/backup-policy"), json!({ "BackupPolicy": { "Status": "ENABLED" } }));
            }
            objects.insert(format!("file-systems/{id}"), made.clone());
            json_reply(StatusCode::CREATED, &made)
        }
        ("POST", ["mount-targets"]) if has(objects, "mount-targets", &["FileSystemId", "SubnetId"]) => refused(StatusCode::CONFLICT, "MountTargetConflict"),
        ("POST", ["mount-targets"]) => {
            let Some(subnet) = objects.get(&format!("Subnets/{}", text(&call.body, "/SubnetId"))).cloned() else { return refused(StatusCode::BAD_REQUEST, "SubnetNotFound") };
            let number = objects.next_id();
            let (id, location) = (
                format!("fsmt-{number:017x}"),
                json!({ "AvailabilityZoneName": subnet["availabilityZone"], "AvailabilityZoneId": subnet["availabilityZoneId"], "VpcId": subnet["vpcId"], "IpAddress": format!("10.0.{number}.5") }),
            );
            let target = objects.instantiate("mount-targets", &merged(merged(call.body.clone(), &location), &json!({ "MountTargetId": id })));
            let groups = call.body.get("SecurityGroups").cloned().unwrap_or_else(|| json!(["sg-default"]));
            objects.insert(format!("mount-targets/{id}/security-groups"), json!({ "SecurityGroups": groups }));
            objects.insert(format!("mount-targets/{id}"), target.clone());
            json_reply(StatusCode::OK, &target)
        }
        ("POST", ["resource-tags", id]) => {
            let filesystem = format!("file-systems/{id}");
            let tags = objects.get(&filesystem).map(|held| tagged(array(held, "/Tags"), array(&call.body, "/Tags")));
            let is_tagged = tags.is_some_and(|tags| objects.edit(&filesystem, &json!({ "Tags": tags })).is_some());
            if is_tagged { reply(StatusCode::OK, "") } else { refused(StatusCode::NOT_FOUND, "FileSystemNotFound") }
        }
        ("PUT", ["file-systems", _]) => {
            let throughput = json!({ "ThroughputMode": call.body["ThroughputMode"], "ProvisionedThroughputInMibps": call.body["ProvisionedThroughputInMibps"] });
            objects.edit(&place, &throughput).map_or_else(|| refused(StatusCode::NOT_FOUND, "FileSystemNotFound"), |held| json_reply(StatusCode::ACCEPTED, held))
        }
        ("PUT", ["file-systems", id, "policy"]) => {
            let policy = json!({ "FileSystemId": id, "Policy": call.body["Policy"] });
            objects.insert(place, policy.clone());
            json_reply(StatusCode::OK, &policy)
        }
        ("PUT", ["file-systems", _, "backup-policy"]) => {
            let status = if at(&call.body, "/BackupPolicy/Status") == "ENABLED" { "ENABLING" } else { "DISABLING" };
            let policy = json!({ "BackupPolicy": { "Status": status } });
            objects.insert(place, policy.clone());
            json_reply(StatusCode::OK, &policy)
        }
        ("PUT", ["mount-targets", _, "security-groups"]) => {
            objects.insert(place, call.body.clone());
            reply(StatusCode::NO_CONTENT, "")
        }
        ("DELETE", ["file-systems", id]) if objects.values("mount-targets").any(|target| target["FileSystemId"] == **id) => refused(StatusCode::CONFLICT, "FileSystemInUse"),
        ("DELETE", _) if objects.remove(&place).is_some() => reply(StatusCode::NO_CONTENT, ""),
        _ => refused(StatusCode::NOT_FOUND, "FileSystemNotFound"),
    }
}

// --- [ENCODING]

fn tagged(held: &[Value], added: &[Value]) -> Vec<Value> {
    let kept = held.iter().filter(|tag| added.iter().all(|other| other["Key"] != tag["Key"]));
    kept.chain(added).cloned().collect()
}

fn lowered(name: &str) -> String { name.split_at_checked(1).map_or_default(|(first, rest)| format!("{}{rest}", first.to_ascii_lowercase())) }

fn nested(query: &[(String, String)]) -> Value {
    let stated = query.iter().filter(|(name, _)| !["Action", "Version"].contains(&name.as_str())).map(|(name, value)| name.rsplit('.').fold(json!(value), |inner, part| json!({ (part): inner })));
    numbered(stated.fold(json!({}), |form, field| merged(form, &field)))
}

fn numbered(value: Value) -> Value {
    match value {
        Value::Object(fields) => {
            let is_list = fields.keys().all(|name| name.parse::<usize>().is_ok());
            let fields = fields.into_iter().map(|(name, field)| (name, numbered(field)));
            if is_list { fields.sorted_by_key(|(name, _)| name.parse::<usize>().ok()).map(|(_, field)| field).collect() } else { fields.collect() }
        }
        value => value,
    }
}

fn element(name: &str, value: &Value) -> String {
    let content: String = match value {
        Value::Null => return String::new(),
        Value::Array(items) => return items.iter().map(|item| element(name, item)).collect(),
        Value::Object(fields) => fields.iter().map(|(name, field)| element(name, field)).collect(),
        Value::String(text) => text.replace('&', "&amp;").replace('<', "&lt;"),
        Value::Bool(_) | Value::Number(_) => value.to_string(),
    };
    format!("<{name}>{content}</{name}>")
}
