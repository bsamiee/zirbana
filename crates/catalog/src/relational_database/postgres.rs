//! PostgreSQL, the member of the relational database category, by the options of a request of its database.

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::Deserialize;
use serde::de::value::MapAccessDeserializer;
use serde::de::{self, MapAccess};
use serde_with::serde_as;
use zirbana_types::{Formed, Forms};

/// A request of a PostgreSQL database.
#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Postgres {
    /// Extensions the database installs.
    #[serde(default)]
    pub extensions: Vec<String>,
    /// Wanted structure of the database, written as its folder alone or with the hazards a change may carry.
    #[serde_as(deserialize_as = "Option<Formed<Structure>>")]
    #[serde(default)]
    #[schemars(schema_with = "folder_or_structure")]
    pub structure: Option<Structure>,
}

/// Wanted structure of a database: a folder of SQL in its app's folder, and the hazards a change of it may carry.
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Structure {
    /// Folder of SQL.
    pub folder: String,
    /// Hazard kinds a change that loses data may carry, in the diff tool's own words.
    #[serde(default)]
    pub allow: Vec<String>,
}

/// The two forms a writer states a structure in, as the description shows them: its folder alone, or its fields.
fn folder_or_structure(generator: &mut SchemaGenerator) -> Schema { json_schema!({ "anyOf": [{ "type": "string" }, generator.subschema_for::<Structure>()] }) }

impl<'de> Forms<'de> for Structure {
    const EXPECTED: &'static str = "a folder of SQL, or `{ folder, allow }`";

    fn word<E>(word: &str) -> Result<Self, E>
    where E: de::Error {
        Ok(Self { folder: word.to_owned(), allow: Vec::new() })
    }

    fn entries<A>(map: A) -> Result<Self, A::Error>
    where A: MapAccess<'de> {
        Self::deserialize(MapAccessDeserializer::new(map))
    }
}
