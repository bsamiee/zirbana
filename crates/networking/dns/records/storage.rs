use std::collections::BTreeSet;

use hickory_resolver::proto::rr::rdata::svcb::{SvcParamKey, SvcParamValue};
use hickory_resolver::proto::rr::rdata::{CNAME, HTTPS, NS, PTR, SVCB};
use hickory_resolver::proto::rr::{Name, RData};
use serde::{Serialize, Serializer};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Serialize)]
struct Binding<'record> {
    svc_priority: u16,
    target_name: String,
    svc_params: &'record [(SvcParamKey, SvcParamValue)],
}

impl<'record> From<&'record SVCB> for Binding<'record> {
    fn from(record: &'record SVCB) -> Self { Self { svc_priority: record.svc_priority, target_name: record.target_name.to_ascii(), svc_params: &record.svc_params } }
}

#[derive(Serialize)]
#[serde(rename_all = "UPPERCASE")]
enum Value<'record> {
    Cname(String),
    Https(Binding<'record>),
    Mx {
        preference: u16,
        exchange: String,
    },
    Ns(String),
    Ptr(String),
    Srv {
        priority: u16,
        weight: u16,
        port: u16,
        target: String,
    },
    Svcb(Binding<'record>),
    #[serde(untagged)]
    Other(&'record RData),
}

impl<'record> From<&'record RData> for Value<'record> {
    fn from(value: &'record RData) -> Self {
        match value {
            RData::CNAME(CNAME(target)) => Self::Cname(target.to_ascii()),
            RData::HTTPS(HTTPS(binding)) => Self::Https(binding.into()),
            RData::MX(mail) => Self::Mx { preference: mail.preference, exchange: mail.exchange.to_ascii() },
            RData::NS(NS(server)) => Self::Ns(server.to_ascii()),
            RData::PTR(PTR(target)) => Self::Ptr(target.to_ascii()),
            RData::SRV(service) => Self::Srv { priority: service.priority, weight: service.weight, port: service.port, target: service.target.to_ascii() },
            RData::SVCB(binding) => Self::Svcb(binding.into()),
            value => Self::Other(value),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn name<S: Serializer>(name: &Name, serializer: S) -> Result<S::Ok, S::Error> { serializer.serialize_str(&name.to_ascii()) }

pub(super) fn values<S: Serializer>(values: &BTreeSet<RData>, serializer: S) -> Result<S::Ok, S::Error> {
    if serializer.is_human_readable() { serializer.collect_seq(values.iter().map(Value::from)) } else { values.serialize(serializer) }
}
