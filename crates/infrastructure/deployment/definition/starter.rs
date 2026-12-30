use core::{fmt::Display, iter, num::NonZero};
use std::collections::BTreeSet;

use itertools::Itertools;
use nonempty_collections::NEVec;
use serde_json::Value;
use zirbana::machine::Ssh;
use zirbana::names::{Domain, Name};
use zirbana_build::{Application, Content, Dockerfile, Ecosystem};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CHOICES]

pub(crate) struct Starter {
    pub(crate) backend: Name,
    pub(crate) apps: Vec<StarterApp>,
    pub(crate) remote: Option<Remote>,
}

pub(crate) struct StarterApp {
    pub(crate) id: Name,
    pub(crate) source: Content,
    pub(crate) entry: Option<NEVec<String>>,
    pub(crate) port: Option<NonZero<u16>>,
}

pub(crate) struct Remote {
    pub(crate) ssh: Ssh,
    pub(crate) environment: Name,
    pub(crate) domain: Option<Domain>,
}

impl Starter {
    pub(super) fn apps(&self) -> Vec<Call> { self.apps.iter().map(StarterApp::call).collect() }

    pub(super) fn server(&self) -> Option<Call> {
        self.remote.as_ref().map(|Remote { ssh: Ssh { host, user, port }, .. }| {
            let options = iter::chain([("host", Term::text(host))], user.as_ref().map(|user| ("user", Term::text(user)))).chain(port.map(|port| ("port", Term::Number(port))));
            let access = Call { builder: "ssh", options: options.collect(), .. };
            Call { builder: "machine", keys: vec![Term::text("server"), Term::Call(access)], .. }
        })
    }

    pub(super) fn environment(&self) -> Option<Call> {
        self.remote.as_ref().map(|Remote { environment, domain, .. }| {
            let ingress = domain.as_ref().map(|_| Term::Call(Call { builder: "ingress", declared: vec![Term::Server], .. }));
            let zone = domain.as_ref().map(|domain| ("zone", Term::Call(Call { builder: "external_zone", keys: vec![Term::text(domain)], .. })));
            Call { builder: "environment", keys: vec![Term::text(environment)], declared: iter::chain([Term::Server], ingress).collect(), options: zone.into_iter().collect() }
        })
    }
}

impl StarterApp {
    fn call(&self) -> Call {
        let (builder, path, binary) = match &self.source {
            Content::Application(Application { ecosystem: Ecosystem::Node { folder, .. }, .. }) => ("node", folder, None),
            Content::Application(Application { ecosystem: Ecosystem::Python { folder }, .. }) => ("python", folder, None),
            Content::Application(Application { ecosystem: Ecosystem::Rust { folder, binary }, .. }) => ("rust", folder, binary.as_ref()),
            Content::Application(Application { ecosystem: Ecosystem::Dotnet { project }, .. }) => ("dotnet", project, None),
            Content::Dockerfile(Dockerfile { path, .. }) => ("dockerfile", path, None),
            Content::Files { folder, .. } => ("files", folder, None),
        };
        let source = Call { builder, keys: vec![Term::text(format_args!("./{}", path.display()))], options: binary.map(|binary| ("bin", Term::text(binary))).into_iter().collect(), .. };
        let entry = self.entry.as_ref().map(|entry| ("entry", Term::Words(entry.iter().cloned().collect())));
        let web = iter::chain(entry, self.port.map(|port| ("port", Term::Number(port)))).collect_vec();
        let processes = (!web.is_empty()).then_some(("processes", Term::Web(web)));
        Call { builder: "app", keys: vec![Term::text(&self.id), Term::Call(source)], options: processes.into_iter().collect(), .. }
    }
}

// --- [DECLARATIONS]

pub(super) enum Term {
    Text(String),
    Number(NonZero<u16>),
    Words(Vec<String>),
    Server,
    Web(Vec<(&'static str, Self)>),
    Call(Call),
}

impl Term {
    fn text(text: impl Display) -> Self { Self::Text(text.to_string()) }
}

pub(super) struct Call {
    pub(super) builder: &'static str,
    pub(super) keys: Vec<Term> = Vec::new(),
    pub(super) declared: Vec<Term> = Vec::new(),
    pub(super) options: Vec<(&'static str, Term)> = Vec::new(),
}

impl Call {
    pub(super) fn builders(&self) -> BTreeSet<&'static str> {
        let terms = iter::chain(&self.keys, &self.declared).chain(self.options.iter().map(|(_, term)| term));
        let within = terms.filter_map(|term| match term {
            Term::Call(call) => Some(call.builders()),
            Term::Text(_) | Term::Number(_) | Term::Words(_) | Term::Server | Term::Web(_) => None,
        });
        iter::chain([self.builder], within.flatten()).collect()
    }
}

// --- [SYNTAX]

pub(super) struct Syntax {
    pub(super) name: fn(&str) -> String,
    pub(super) declared: (&'static str, &'static str) = ("", ""),
    pub(super) options: (&'static str, &'static str, &'static str),
    pub(super) web: (&'static str, &'static str),
    pub(super) field: (&'static str, &'static str) = ("", ": "),
}

pub(super) struct Parts {
    pub(super) imports: String,
    pub(super) server: Option<String>,
    pub(super) backend: String,
    pub(super) declared: String,
}

impl Syntax {
    pub(super) fn parts(&self, starter: &Starter) -> Parts {
        let (apps, server, environment, local) = (starter.apps(), starter.server(), starter.environment(), Call { builder: "local", .. });
        let builders = iter::chain(&apps, &server).chain(&environment).flat_map(Call::builders).chain(["backend", "local"]).collect::<BTreeSet<_>>();
        Parts {
            imports: builders.into_iter().map(self.name).join(", "),
            server: server.map(|server| self.call(&server)),
            backend: quoted(&starter.backend),
            declared: iter::chain(&apps, &environment).chain([&local]).format_with("", |call, out| out(&format_args!("    {},\n", self.call(call)))).to_string(),
        }
    }

    fn call(&self, Call { builder, keys, declared, options }: &Call) -> String {
        let written = |terms: &[Term]| terms.iter().map(|term| self.term(term)).join(", ");
        let ((first, last), (open, separator, close)) = (self.declared, self.options);
        let declared = (!declared.is_empty()).then(|| format!("{first}{}{last}", written(declared)));
        let options = (!options.is_empty()).then(|| format!("{open}{}{close}", options.iter().map(|(name, term)| format!("{name}{separator}{}", self.term(term))).format(", ")));
        let keys = (!keys.is_empty()).then(|| written(keys));
        format!("{}({})", (self.name)(builder), [keys, declared, options].into_iter().flatten().format(", "))
    }

    fn term(&self, term: &Term) -> String {
        match term {
            Term::Text(text) => quoted(text),
            Term::Number(number) => number.to_string(),
            Term::Words(words) => format!("[{}]", words.iter().map(quoted).format(", ")),
            Term::Server => "server".to_owned(),
            Term::Web(fields) => {
                let ((first, last), (open, separator)) = (self.web, self.field);
                format!("{first}{}{last}", fields.iter().map(|(name, term)| format!("{open}{}{separator}{}", (self.name)(name), self.term(term))).format(", "))
            }
            Term::Call(call) => self.call(call),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn quoted(text: impl AsRef<str>) -> String { Value::from(text.as_ref()).to_string() }
