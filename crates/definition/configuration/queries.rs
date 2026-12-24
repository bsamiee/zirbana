use zirbana_postgres::statements::Description;

use crate::variables::Variables;
use crate::{Target, python, typescript};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Query<'app> {
    pub resource: &'app str,
    pub statement: String,
    pub description: Description,
}

#[derive(Debug, thiserror::Error)]
pub enum QueryError {
    #[error("cannot generate query `{resource}.{query}`: {reason}")]
    Unsupported { resource: String, query: String, reason: String },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Target {
    pub fn render_with_queries(&self, app: &zirbana::app::App, statements: &[Query<'_>]) -> Result<String, QueryError> {
        let Some(first) = statements.first() else { return Ok(self.render(app)) };
        let variables = Variables::from(app);
        match self {
            Self::TypeScript | Self::JavaScript => {
                let typed = matches!(self, Self::TypeScript);
                let queries = typescript::queries::render(statements, typed)?;
                Ok(typescript::render(app, &variables, typed, Some(queries)))
            }
            Self::Python => Ok(python::render(app, variables, Some(python::queries::render(statements)?))),
            Self::Rust { .. } | Self::CSharp { .. } => Err(QueryError::Unsupported {
                resource: first.resource.to_owned(),
                query: first.description.name.clone(),
                reason: "named SQL queries require a Node or Python application".to_owned(),
            }),
        }
    }
}
