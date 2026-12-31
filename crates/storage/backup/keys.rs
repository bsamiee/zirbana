use core::fmt::Display;

use itertools::Itertools;
use jiff::SignedDuration;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use uuid::Uuid;

use crate::archives::{ArchiveId, Subject};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, parse_display::Display, parse_display::FromStr)]
#[display(style = "lowercase")]
pub enum Extent {
    Archive,
    Subject,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, parse_display::Display, parse_display::FromStr)]
pub(crate) enum Event {
    #[display("reservation/{extent}/{archive}")]
    Reservation { extent: Extent, archive: ArchiveId },
    #[display("deletion/{archive}{successor}")]
    Deletion {
        archive: ArchiveId,
        #[display("/{}", opt)]
        successor: Option<Uuid>,
    },
    #[display("lease/{renewal}/{term}")]
    Lease { renewal: u32, term: SignedDuration },
    #[display("rehearsal/{archive}")]
    Rehearsal { archive: ArchiveId },
    #[display("closing")]
    Closing,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, parse_display::Display, parse_display::FromStr)]
#[display(".journal/{request}/{event}")]
pub(crate) struct Entry {
    pub(crate) request: Uuid,
    pub(crate) event: Event,
}

#[derive(Debug, parse_display::Display, parse_display::FromStr)]
#[display("{0}")]
pub(crate) enum Item {
    Archive(Uuid),
    Entry(Entry),
}

#[derive(Debug, Clone)]
pub(crate) struct Keys {
    pub(crate) prefix: String,
}

impl Keys {
    pub(crate) fn new(prefix: &str) -> Self {
        let folder = prefix.trim_matches('/');
        Self { prefix: if folder.is_empty() { String::new() } else { format!("{folder}/") } }
    }

    pub(crate) fn address(&self, Subject { service, name }: &Subject, item: &dyn Display) -> String { format!("{}{}/{}/{item}", self.prefix, escape(service), escape(name)) }

    pub(crate) fn parse(&self, key: &str) -> Option<(Subject, Item)> {
        let [service, name, item] = key.strip_prefix(&self.prefix)?.splitn(3, '/').collect_array()?;
        let (subject, item) = (Subject { service: unescape(service)?, name: unescape(name)? }, item.parse::<Item>().ok()?);
        (self.address(&subject, &item) == key).then_some((subject, item))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn escape(text: &str) -> String {
    const ESCAPED: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'_');
    utf8_percent_encode(text, ESCAPED).to_string().replace('%', "=")
}

fn unescape(text: &str) -> Option<String> { String::from_utf8(percent_decode_str(&text.replace('=', "%")).collect()).ok() }
