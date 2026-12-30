use core::iter;
use std::path::PathBuf;

use genco::{Tokens, lang::Lang};
use nonempty_collections::NEVec;
use zirbana::app::App;
use zirbana::resource::Request;

use crate::access::{Access, Library};
use crate::errors::RenderError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(crate) enum Content {
    Reader,
    Connections,
    Messages,
    Queries,
    Clients,
}

impl Content {
    fn is_declared(self, app: &App) -> bool {
        match self {
            Self::Reader | Self::Connections => true,
            Self::Messages => app.resources.values().any(|request| request.message().is_some()),
            Self::Queries => app.resources.values().any(|request| matches!(request, Request::Postgres(database) if database.queries.is_some())),
            Self::Clients => app.resources.values().any(|request| matches!(request, Request::Process(_))),
        }
    }

    pub(crate) const fn is_written(self, access: &Access<'_>) -> bool {
        match self {
            Self::Reader => true,
            Self::Connections => matches!(access.library, Library::Embedded),
            Self::Messages => !access.messages.types.declarations.is_empty(),
            Self::Queries => !access.queries.is_empty(),
            Self::Clients => !access.clients.is_empty(),
        }
    }
}

pub(crate) struct Layout {
    pub(crate) folder: &'static str,
    pub(crate) reader: &'static str,
    pub(crate) beside: &'static [(Content, &'static str)],
    pub(crate) copies_fixtures: bool,
}

impl Layout {
    pub(crate) fn files(&self, app: &App) -> impl Iterator<Item = &'static str> {
        let beside = self.beside.iter().filter(|(content, _)| content.is_declared(app)).map(|(_, file)| *file);
        iter::chain([self.reader], beside)
    }
}

pub(crate) type Files = Result<Vec<(PathBuf, String)>, NEVec<RenderError>>;

pub(crate) trait Writer {
    fn layout(&self) -> &'static Layout;

    fn library(&self) -> String;

    fn client_types(&self) -> Option<String> { None }

    fn write(&self, content: Content, file: PathBuf, access: &Access<'_>) -> Files;
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[expect(clippy::expect_used, reason = "Balanced tokens format into an in-memory string")]
pub(crate) fn format_source<L>(tokens: &Tokens<L>) -> String
where L: Lang<Config: Default> {
    tokens.to_file_string().expect("generated source has balanced tokens")
}
