use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use axum::http::{Method, StatusCode};
use reqwest::Url;

use super::{Holdings, Instance, Refused, Reply};

// --- [TYPES] ---------------------------------------------------------------------------

struct Form(BTreeMap<String, String>);

impl Form {
    fn read(body: &[u8]) -> Option<Self> { Some(Self(Url::parse(&format!("http://rds/?{}", str::from_utf8(body).ok()?)).ok()?.query_pairs().into_owned().collect())) }

    fn field(&self, name: &str) -> Option<&str> { self.0.get(name).map(String::as_str) }

    fn number(&self, name: &str) -> Option<u64> { self.field(name)?.parse().ok() }

    fn is_set(&self, name: &str) -> bool { self.field(name) == Some("true") }

    fn listed(&self, name: &str, part: &str) -> impl Iterator<Item = &str> { (1..).map_while(move |at| self.field(&format!("{name}.{at}{part}"))) }

    fn groups(&self) -> Option<BTreeSet<String>> { Some(self.listed("VpcSecurityGroupIds.VpcSecurityGroupId", "").map(str::to_owned).collect::<BTreeSet<_>>()).filter(|groups| !groups.is_empty()) }

    fn nodes(&self) -> Option<u32> { self.field("MultiAZ").map(|standby| 1 + u32::from(standby == "true")) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn answer(cloud: &mut Holdings, _: &Method, _: &str, body: &[u8]) -> Reply {
    let Some(form) = Form::read(body) else { return failed("MalformedQueryString", StatusCode::NOT_FOUND) };
    let action = form.field("Action").unwrap_or_default();
    cloud.writes.extend((!action.starts_with("Describe")).then(|| action.to_owned()));
    let written = match action {
        "DescribeDBInstances" => {
            let wanted = form.field("Filters.Filter.1.Values.Value.1");
            Ok(format!("<DBInstances>{}</DBInstances>", cloud.servers.values().filter(|held| wanted.is_none_or(|name| held.name == name)).map(described).collect::<String>()))
        }
        "CreateDBInstance" => created(cloud, &form),
        "ModifyDBInstance" => modified(cloud, &form),
        "DeleteDBInstance" => deleted(cloud, &form),
        _ => return failed("InvalidAction", StatusCode::BAD_REQUEST),
    };
    match written {
        Ok(result) => (StatusCode::OK, format!(r#"<{action}Response xmlns="http://rds.amazonaws.com/doc/2014-10-31/"><{action}Result>{result}</{action}Result></{action}Response>"#)),
        Err(Refused::Absent) => failed("DBInstanceNotFound", StatusCode::NOT_FOUND),
        Err(Refused::Invalid) => failed("InvalidParameterCombination", StatusCode::BAD_REQUEST),
        Err(Refused::State) => failed("InvalidDBInstanceState", StatusCode::BAD_REQUEST),
        Err(Refused::Taken) => failed("DBInstanceAlreadyExists", StatusCode::BAD_REQUEST),
    }
}

fn failed(code: &str, status: StatusCode) -> Reply {
    (status, format!("<ErrorResponse><Error><Type>Sender</Type><Code>{code}</Code><Message>{code}</Message></Error><RequestId>1</RequestId></ErrorResponse>"))
}

fn created(cloud: &mut Holdings, form: &Form) -> Result<String, Refused> {
    let required = |name: &str| form.field(name).map(str::to_owned).ok_or(Refused::Invalid);
    let ordered = Instance {
        name: required("DBInstanceIdentifier")?,
        engine: required("Engine")?,
        size: required("DBInstanceClass")?,
        nodes: form.nodes().unwrap_or(1),
        storage_gib: form.number("AllocatedStorage").ok_or(Refused::Invalid)?,
        sources: form.groups().unwrap_or_else(|| BTreeSet::from(["sg-default".to_owned()])),
        tags: iter::zip(form.listed("Tags.Tag", ".Key"), form.listed("Tags.Tag", ".Value")).map(|(key, value)| format!("{key}:{value}")).collect(),
        ..Instance::default()
    };
    let reply = described(&Instance { state: Some("creating"), ..ordered.clone() });
    cloud.create(ordered.name.clone(), ordered).map(|()| reply)
}

fn modified(cloud: &mut Holdings, form: &Form) -> Result<String, Refused> {
    let name = form.field("DBInstanceIdentifier").ok_or(Refused::Invalid)?;
    if form.is_set("ApplyImmediately") {
        cloud.resize(name, form.field("DBInstanceClass").map(str::to_owned), form.nodes(), form.number("AllocatedStorage"))?;
        let held = cloud.named(name).ok_or(Refused::Absent)?;
        held.sources = form.groups().unwrap_or_else(|| held.sources.clone());
    }
    cloud.named(name).map(|held| described(held)).ok_or(Refused::Absent)
}

fn deleted(cloud: &mut Holdings, form: &Form) -> Result<String, Refused> {
    let (name, copy) = (form.field("DBInstanceIdentifier").ok_or(Refused::Invalid)?, form.field("FinalDBSnapshotIdentifier").map(str::to_owned));
    let held = cloud.servers.get_mut(name).ok_or(Refused::Absent)?;
    let is_copied = copy.is_some();
    (form.is_set("SkipFinalSnapshot") != is_copied && !(held.is_replica && is_copied)).ok_or(Refused::Invalid)?;
    let takes_no_copy = held.state.is_some_and(|state| matches!(state, "creating" | "failed" | "insufficient-capacity" | "restore-error" | "upgrade-failed") || state.starts_with("incompatible-"));
    (held.state != Some("deleting") && !(takes_no_copy && is_copied)).ok_or(Refused::State)?;
    held.state = Some("deleting");
    let reply = described(held);
    cloud.final_backups.extend(copy);
    if form.field("DeleteAutomatedBackups") != Some("false") {
        cloud.automated_backups.remove(name);
    }
    Ok(reply)
}

fn described(held: &Instance) -> String {
    let Instance { name, engine, size, nodes, storage_gib, .. } = held;
    let state = held.state.unwrap_or("available");
    let groups = held.sources.iter().map(|group| format!("<VpcSecurityGroupMembership><VpcSecurityGroupId>{group}</VpcSecurityGroupId><Status>active</Status></VpcSecurityGroupMembership>"));
    let tags = held.tags.iter().filter_map(|tag| tag.split_once(':')).map(|(key, value)| format!("<Tag><Key>{key}</Key><Value>{value}</Value></Tag>"));
    let origin = if held.is_replica { "<ReadReplicaSourceDBInstanceIdentifier>primary</ReadReplicaSourceDBInstanceIdentifier>" } else { "" };
    format!(
        "<DBInstance><DBInstanceIdentifier>{name}</DBInstanceIdentifier><DbiResourceId>db-{name}</DbiResourceId><Engine>{engine}</Engine><EngineVersion>18.1</EngineVersion>\
         <DBInstanceClass>{size}</DBInstanceClass><DBInstanceStatus>{state}</DBInstanceStatus><AllocatedStorage>{storage_gib}</AllocatedStorage><MultiAZ>{}</MultiAZ>{origin}\
         <VpcSecurityGroups>{}</VpcSecurityGroups><TagList>{}</TagList></DBInstance>",
        *nodes > 1,
        groups.collect::<String>(),
        tags.collect::<String>()
    )
}
