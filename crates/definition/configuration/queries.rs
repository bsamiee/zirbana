use core::fmt;
use core::iter;

use itertools::Itertools;
use validated::Validated;
use zirbana::errors::grouped;
use zirbana_bindings::{pascal, unique_names};
use zirbana_postgres::installation::QualifiedName;
use zirbana_postgres::statements::{BuiltIn, Description, Type};

use crate::errors::RenderError;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [STATEMENTS]

#[derive(Debug)]
pub struct Query<'app> {
    pub resource: &'app str,
    pub description: Description,
}

impl Query<'_> {
    fn file(&self) -> SqlFile { SqlFile { resource: self.resource.to_owned(), query: self.description.name.clone() } }

    pub(crate) fn scalars(&self) -> impl Iterator<Item = &Type> {
        let types = iter::chain(&self.description.parameters, self.description.columns.iter().map(|column| &column.data_type));
        types.map(Type::base).map(|data_type| if let Type::Array(item) = data_type { item.base() } else { data_type })
    }
}

// --- [VALUES]

pub(crate) struct Value<'query, Codec> {
    pub(crate) scalar: Scalar<'query>,
    pub(crate) form: Form,
    pub(crate) codec: Codec,
}

#[derive(Clone, Copy)]
pub(crate) struct Form {
    pub(crate) items: Option<Items>,
    pub(crate) is_nullable: bool,
}

impl Form {
    pub(crate) fn annotation<T>(self, scalar: T, optional: impl Fn(T) -> T, array: impl Fn(T) -> T) -> T {
        let value = match self.items {
            None => scalar,
            Some(Items { is_nullable: true, .. }) => array(optional(scalar)),
            Some(Items { is_nullable: false, .. }) => array(scalar),
        };
        if self.is_nullable { optional(value) } else { value }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Items {
    pub(crate) is_nullable: bool,
    pub(crate) is_domain: bool,
}

pub(crate) enum Scalar<'query> {
    BuiltIn(BuiltIn),
    Enumeration(Enumeration<'query>),
    Range { name: &'query str, subtype: BuiltIn },
    Extension(&'query QualifiedName),
    Unmapped,
}

impl<'query> Scalar<'query> {
    fn new(data_type: &'query Type, enumerations: &[Enumeration<'query>]) -> Self {
        match data_type {
            Type::BuiltIn(built_in) => Self::BuiltIn(*built_in),
            Type::Enumeration { name, .. } => enumerations.iter().find(|enumeration| enumeration.type_name == name).cloned().map_or(Self::Unmapped, Self::Enumeration),
            Type::Range { name, subtype }
                if name.schema == "pg_catalog"
                    && let Type::BuiltIn(subtype) = subtype.base() =>
                Self::Range { name: &name.name, subtype: *subtype },
            Type::Other(name) => Self::Extension(name),
            Type::Array(_) | Type::Composite { .. } | Type::Domain { .. } | Type::Range { .. } => Self::Unmapped,
        }
    }
}

#[derive(Clone)]
pub(crate) struct Enumeration<'query> {
    pub(crate) type_name: &'query QualifiedName,
    pub(crate) labels: &'query [String],
    pub(crate) name: String,
}

// --- [FUNCTIONS]

pub(crate) trait Driver {
    type Codec;

    fn name(&self, file: &str) -> String;

    fn reserved(&self, _resource: &str, _functions: &[String]) -> Vec<String> { Vec::new() }

    fn codec(&self, place: &Place, scalar: &Scalar<'_>) -> Result<Self::Codec, Vec<&'static str>>;
}

pub(crate) struct Database<'query, D: Driver> {
    pub(crate) resource: &'query str,
    pub(crate) enumerations: Vec<Enumeration<'query>>,
    pub(crate) functions: Vec<Function<'query, D>>,
}

impl<'query, D: Driver> Database<'query, D> {
    fn new(driver: &D, resource: &'query str, queries: &[&'query Query<'query>]) -> Validated<Self, RenderError> {
        let names = queries.iter().map(|query| driver.name(&query.description.name)).collect_vec();
        let enumerations = queries.iter().flat_map(|query| query.scalars());
        let enumerations = enumerations.filter_map(|scalar| if let Type::Enumeration { name, labels } = scalar { (!labels.is_empty()).then_some((name, labels.as_slice())) } else { None });
        let enumerations = enumerations.unique_by(|(name, _)| (&name.schema, &name.name)).collect_vec();
        let reserved = driver.reserved(resource, &names);
        let members = unique_names(reserved.iter().map(String::as_str), enumerations.iter().map(|(name, _)| pascal(&name.name)));
        let enumerations = iter::zip(enumerations, members).map(|((type_name, labels), name)| Enumeration { type_name, labels, name }).collect_vec();

        let files = grouped::<_, _, Vec<_>>(iter::zip(&names, queries).map(|(name, query)| (name.as_str(), [*query])));
        let repeated = files.into_iter().flat_map(|(name, queries)| {
            let pairs = queries.array_windows();
            pairs.map(|pair: &[_; 2]| Err(RenderError::RepeatedName { resource: resource.to_owned(), queries: pair.map(|query| query.description.name.clone()), name: name.to_owned() })).collect_vec()
        });
        let repeated = repeated.collect::<Validated<(), _>>();
        let functions = iter::zip(queries, names).map(|(query, name)| Function::new(driver, query, name, &enumerations)).collect::<Validated<Vec<_>, _>>();
        functions.map2(repeated, |functions, ()| Self { resource, enumerations, functions })
    }
}

pub(crate) struct Function<'query, D: Driver> {
    pub(crate) query: &'query Query<'query>,
    pub(crate) name: String,
    pub(crate) parameters: Vec<Value<'query, D::Codec>>,
    pub(crate) columns: Vec<Value<'query, D::Codec>>,
}

impl<'query, D: Driver> Function<'query, D> {
    fn new(driver: &D, query: &'query Query<'query>, name: String, enumerations: &[Enumeration<'query>]) -> Validated<Self, RenderError> {
        let Description { parameters, columns, .. } = &query.description;
        let value = |place: Place, data_type: &'query Type, is_nullable: bool| {
            let (scalar, items) = match data_type.base() {
                Type::Array(item) => (item.base(), Some(Items { is_nullable: item.is_nullable(), is_domain: matches!(**item, Type::Domain { .. }) })),
                scalar => (scalar, None),
            };
            let scalar = Scalar::new(scalar, enumerations);
            match driver.codec(&place, &scalar) {
                Ok(codec) => Ok(Value { scalar, form: Form { items, is_nullable }, codec }),
                Err(features) => Err(RenderError::UnsupportedType { file: query.file(), place, data_type: data_type.to_string(), features }),
            }
        };
        let repeated = columns.iter().map(|column| &column.name).duplicates().map(|column| Err(RenderError::RepeatedColumn { file: query.file(), column: column.clone() }));
        let parameters = iter::zip(1.., parameters).map(|(number, data_type)| value(Place::Parameter(number), data_type, data_type.is_nullable()));
        let columns = columns.iter().map(|column| value(Place::Column(column.name.clone()), &column.data_type, column.is_nullable));
        repeated.collect::<Validated<(), _>>().map3(parameters.collect(), columns.collect(), |(), parameters, columns| Self { query, name, parameters, columns })
    }
}

// --- [FAILURES]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SqlFile {
    pub resource: String,
    pub query: String,
}

impl fmt::Display for SqlFile {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { write!(formatter, "`{}.sql` of `{}`", self.query, self.resource) }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    Parameter(usize),
    Column(String),
}

impl fmt::Display for Place {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Parameter(number) => write!(formatter, "takes `${number}`"),
            Self::Column(name) => write!(formatter, "returns `{name}`"),
        }
    }
}

pub(crate) fn remedy(features: &[&str]) -> impl fmt::Display {
    fmt::from_fn(move |formatter| match features {
        [] => formatter.write_str("for which `sqlx` has no type. Cast it to `text`"),
        features =>
            write!(formatter, "which needs the feature {}. Enable it in `Cargo.toml`, or cast to `text`", features.iter().format_with(" or ", |feature, format| format(&format_args!("`{feature}`")))),
    })
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn resolve<'query, D: Driver>(driver: &D, queries: &'query [Query<'query>]) -> Validated<Vec<Database<'query, D>>, RenderError> {
    let resources = grouped::<_, _, Vec<_>>(queries.iter().map(|query| (query.resource, [query])));
    resources.into_iter().map(|(resource, queries)| Database::new(driver, resource, &queries)).collect()
}
