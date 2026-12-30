use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use heck::ToUpperCamelCase;
use serde_json::Value;
use zirbana::schema::Annotation;

use crate::annotations::Annotations;
use crate::declarations::{Admitted, Body, Case, Declaration, Field, Form, Presence, Type, split_qualified, unique};
use crate::schema::{Definitions, Members, Node, Shape, Width, suffixed};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub(crate) enum Contract<'node, 'schema> {
    Definition(&'node Annotations<'schema>),
    Input,
    Output,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Source<'node, 'schema> {
    pub(crate) contract: Contract<'node, 'schema>,
    pub(crate) definitions: &'node Definitions<'schema>,
}

#[derive(Debug, Default)]
pub(crate) struct Lowering<'schema> {
    names: BTreeSet<String>,
    templates: BTreeMap<&'schema str, &'schema str>,
    references: BTreeMap<(bool, &'schema str), Type>,
    declarations: BTreeMap<String, Declaration<'schema>>,
}

impl<'schema> Lowering<'schema> {
    pub(crate) fn new(names: impl IntoIterator<Item = String>, templates: impl IntoIterator<Item = (&'schema str, &'schema str)>) -> Self {
        Self { names: names.into_iter().collect(), templates: templates.into_iter().collect(), ..Self::default() }
    }

    pub(crate) fn finish(self) -> BTreeMap<String, Declaration<'schema>> { self.declarations }

    pub(crate) fn root(&mut self, source: Source<'_, 'schema>, node: &Node<'schema>, name: &str) -> Type {
        match node.shape.reference() {
            Some(reference) => self.reference(source, reference, name, Some(name)),
            None => self.lower(source, node, name),
        }
    }

    pub(crate) fn lower(&mut self, source: Source<'_, 'schema>, node: &Node<'schema>, name: &str) -> Type {
        let below = |word: &str| if matches!(source.contract, Contract::Definition(_)) { name.to_owned() } else { suffixed(name, [word]) };
        let value = match (source.contract, &node.shape) {
            (Contract::Definition(annotations), _) if let Some(own) = self.annotated(source, annotations, node, name) => own,
            (Contract::Definition(annotations), shape) if matches!(node.annotation, Some(Annotation::Reference(_))) || matches!(shape, Shape::Words(_) | Shape::Literal(_) | Shape::Union { .. }) => {
                let cases = self.cases(source, annotations, node, name);
                self.choice(name, &cases)
            }
            (Contract::Definition(_), Shape::Record(members)) => {
                let fields = self.fields(source, name, [members]);
                self.anonymous(name, node.description, Body::Record(fields))
            }
            (Contract::Definition(_), Shape::Integer(_)) => Type(Form::Integer(Width { unsigned: false, wide: false })),
            (Contract::Definition(_), Shape::Uuid | Shape::Microseconds) | (_, Shape::Text) => Type(Form::Text),
            (_, Shape::Words(_) | Shape::Record(_) | Shape::Union { .. }) => self.declare(source, node, name, name),
            (_, Shape::Reference(target)) => self.reference(source, target, name, None),
            (_, Shape::List { item, non_empty }) => Type(Form::List { item: Box::new(self.lower(source, item, &below("item"))), non_empty: *non_empty }),
            (_, Shape::Map(item)) => Type(Form::Map(Box::new(self.lower(source, item, &below("value"))))),
            (_, Shape::Tuple(items)) => Type(Form::Tuple(iter::zip(1_usize.., items).map(|(position, item)| Box::new(self.lower(source, item, &format!("{name}{position}")))).collect())),
            (_, Shape::Any | Shape::Never) => Type(Form::Json),
            (_, Shape::Parameter) => Type(Form::Parameter),
            (_, Shape::Null) => Type(Form::Null),
            (_, Shape::Boolean) => Type(Form::Boolean),
            (_, Shape::Integer(width)) => Type(Form::Integer(*width)),
            (_, Shape::Number) => Type(Form::Number),
            (_, Shape::Uuid) => Type(Form::Uuid),
            (_, Shape::Microseconds) => Type(Form::Microseconds),
            (_, Shape::Literal(value)) => Type(Form::Literal(value.clone())),
        };
        value.nullable(node.nullable)
    }

    fn reference(&mut self, source: Source<'_, 'schema>, reference: &str, context: &str, preferred: Option<&str>) -> Type {
        let Some((key, node)) = source.definitions.get(reference) else { return Type(Form::Json) };
        let slot = (matches!(source.contract, Contract::Output), key);
        if let Some(known) = self.references.get(&slot) {
            return known.clone();
        }
        let value = match source.contract {
            Contract::Definition(annotations) => self.definition(source, annotations, key, node, context),
            Contract::Input | Contract::Output => self.message(source, key, node, context, preferred),
        };
        self.references.insert(slot, value.clone());
        value
    }

    fn fields<'node>(&mut self, source: Source<'node, 'schema>, name: &str, parts: impl IntoIterator<Item = &'node Members<'schema>>) -> Vec<Field<'schema>> {
        let fields = source.definitions.fields(parts).into_iter().map(|(key, node, required)| {
            let is_payload = matches!(node.shape, Shape::Record(_)) && name.ends_with(&suffixed("", [key]));
            let value = self.lower(source, node, &suffixed(name, [if is_payload { "fields" } else { key }]));
            let presence = match (source.contract, &value.0) {
                _ if required => Presence::Required,
                (Contract::Input, Form::Nullable(_)) if node.has_default => Presence::ExplicitNull,
                _ => Presence::Optional,
            };
            Field { name: key, description: node.description, presence, value }
        });
        fields.collect()
    }

    // --- [DEFINITIONS]

    fn annotated(&mut self, source: Source<'_, 'schema>, annotations: &Annotations<'schema>, node: &Node<'schema>, name: &str) -> Option<Type> {
        match (&node.annotation, &node.shape) {
            (Some(annotation), Shape::List { item, non_empty }) => {
                let item = Node { annotation: Some(annotation.clone()), ..Node::clone(item) };
                Some(Type(Form::List { item: Box::new(self.lower(source, &item, name)), non_empty: *non_empty }))
            }
            (_, Shape::Map(item)) if matches!(item.shape, Shape::Any) => Some(Type(Form::Json)),
            (annotation, Shape::Map(item)) => {
                let admitted = match annotation {
                    Some(Annotation::Public) => Admitted::Public,
                    Some(Annotation::Rows(_) | Annotation::Unnamed) => Admitted::Unnamed,
                    _ => Admitted::Named,
                };
                let value = Case { name: item.label(), description: None, value: self.lower(source, item, name).admitting(admitted) };
                let linked = annotations.link(source.definitions, item).map_or_default(|link| annotations.cases(&[link.child.kind], Some(&link.child)));
                let recorded = annotations.recording(source.definitions, item).map_or_default(|_| annotations.bound());
                let cases = iter::once(value).chain(linked).chain(recorded).collect::<Vec<_>>();
                Some(Type(Form::Map(Box::new(self.choice(name, &cases)))))
            }
            (&Some(Annotation::Key(tag)), _) => annotations.tagged(tag).map(|request| Type(Form::Key(request.handle.clone()))),
            (&Some(Annotation::Copied(tag)), _) => annotations.tagged(tag).map(|request| Type(Form::Handle(request.handle.clone()))),
            (Some(Annotation::Kind { .. }), _) => Some(Type(Form::Text)),
            _ => None,
        }
    }

    fn definition(&mut self, source: Source<'_, 'schema>, annotations: &Annotations<'schema>, key: &'schema str, node: &Node<'schema>, context: &str) -> Type {
        let own = match (&node.annotation, annotations.handle(key, None)) {
            (_, Some(handle)) => return Type(Form::Handle(handle.to_owned())),
            (&Some(Annotation::Kind { word, .. }), None) => {
                let handles = annotations.cases(&[word], None);
                return if handles.is_empty() { Type(Form::Text) } else { self.choice(context, &handles) };
            }
            (Some(Annotation::Outputs(_)), None) => Form::Expression { name: key.to_owned(), admitted: Admitted::Named },
            (Some(Annotation::Tree), None) => Form::Tree(key.to_owned()),
            (_, None) => Form::Declared(key.to_owned()),
        };
        self.references.insert((false, key), Type(own.clone()));
        let variant = |lowering: &mut Self, (index, case): (usize, &Node<'schema>)| match annotations.handle(key, Some(index)) {
            Some(handle) => vec![Case { name: case.label(), description: case.description, value: Type(Form::Handle(handle.to_owned())) }],
            None => lowering.cases(source, annotations, case, &case.case_name(key)),
        };
        let body = match (&own, &node.shape) {
            (Form::Expression { .. }, Shape::Union { cases, .. }) => {
                let written = cases.iter().enumerate().filter(|(index, case)| case.shape.fields().is_none() || annotations.handle(key, Some(*index)).is_some());
                Body::Expression(written.flat_map(|case| variant(self, case)).map(|case| case.value).collect())
            }
            (Form::Tree(_), shape) => Body::Tree(shape.cases().iter().find_map(|case| case.shape.reference()).map_or(Type(Form::Text), |leaf| self.reference(source, leaf, key, None))),
            (_, Shape::Union { cases, .. }) => {
                let cases = cases.iter().enumerate().flat_map(|case| variant(self, case)).collect::<Vec<_>>();
                self.chosen(&cases)
            }
            (_, Shape::Record(members)) => Body::Record(self.fields(source, key, [members])),
            (_, Shape::Words(_) | Shape::Literal(_)) => Body::choice(&self.cases(source, annotations, node, key)),
            (..) if matches!(node.annotation, Some(Annotation::Reference(_))) => Body::choice(&self.cases(source, annotations, node, key)),
            (..) => Body::Alias(self.lower(source, node, key)),
        };
        self.declarations.insert(key.to_owned(), Declaration { description: node.description, is_anonymous: false, body });
        Type(own)
    }

    fn cases(&mut self, source: Source<'_, 'schema>, annotations: &Annotations<'schema>, node: &Node<'schema>, name: &str) -> Vec<Case<'schema>> {
        match (&node.annotation, &node.shape) {
            (Some(Annotation::Reference(kinds)), _) => annotations.cases(kinds, annotations.child(kinds).as_ref()),
            (_, Shape::Words(words)) => {
                let literal = |text: &str| Type(Form::Literal(Value::from(text)));
                words.iter().map(|word| Case { name: suffixed("", [&word.text]), description: word.description, value: literal(&word.text) }).collect()
            }
            (_, Shape::Literal(value)) => vec![Case { name: suffixed("", value.as_str()), description: node.description, value: Type(Form::Literal(value.clone())) }],
            (_, Shape::Union { cases, .. }) => cases.iter().flat_map(|case| self.cases(source, annotations, case, &case.case_name(name))).collect(),
            _ => {
                let value = self.lower(source, node, name);
                let label = Some(node.label()).filter(|label| !label.is_empty());
                let name = label.unwrap_or_else(|| value.handle().or_else(|| value.declared()).map_or("Value", |own| split_qualified(own).1).to_owned());
                vec![Case { name, description: node.description, value }]
            }
        }
    }

    fn choice(&mut self, name: &str, cases: &[Case<'schema>]) -> Type {
        match self.chosen(cases) {
            Body::Alias(only) => only,
            body => self.anonymous(name, None, body),
        }
    }

    fn chosen(&self, cases: &[Case<'schema>]) -> Body<'schema> {
        match cases {
            [one @ .., Case { value: Type(Form::List { item, non_empty }), .. }] if self.is_choice(item, one) => Body::Alias(Type(Form::OneOrMany { item: item.clone(), non_empty: *non_empty })),
            cases => Body::choice(cases),
        }
    }

    fn is_choice(&self, value: &Type, cases: &[Case<'schema>]) -> bool {
        match Body::choice(cases) {
            Body::Alias(only) => only == *value,
            body => value.declared().and_then(|name| self.declarations.get(name)).is_some_and(|own| own.body == body),
        }
    }

    fn anonymous(&mut self, name: &str, description: Option<&'schema str>, body: Body<'schema>) -> Type {
        let is_joined =
            |(known, own): &(&String, &Declaration<'schema>)| own.is_anonymous && own.body == body && !matches!(body, Body::Record(_)) && split_qualified(known.as_str()).0 == split_qualified(name).0;
        let known = self.declarations.iter().find(is_joined).map(|(known, _)| known.clone());
        Type(Form::Declared(known.unwrap_or_else(|| {
            let name = unique(&mut self.names, name);
            self.declarations.insert(name.clone(), Declaration { description, is_anonymous: true, body });
            name
        })))
    }

    // --- [MESSAGES]

    fn message(&mut self, source: Source<'_, 'schema>, key: &'schema str, node: &Node<'schema>, context: &str, preferred: Option<&str>) -> Type {
        let family = node.family.filter(|_| matches!(source.contract, Contract::Output));
        let template = family.and_then(|family| Some((family, *self.templates.get(family)?)));
        let base = key.trim_end_matches(|digit: char| digit.is_ascii_digit());
        let is_numbered = key.strip_prefix(base).and_then(|suffix| suffix.parse::<usize>().ok()).is_some_and(|number| number > 1) && source.definitions.get(base).is_some();
        let hint = template.map(|(family, _)| family).or(preferred).unwrap_or(if is_numbered { base } else { key });
        match (&node.shape, template) {
            (Shape::Record(members), Some((family, generic)))
                if generic != key
                    && let Some(applied) = self.specialize(source, family, generic, members) =>
                applied,
            (Shape::Words(_) | Shape::Record(_) | Shape::Union { .. }, _) => {
                let name = hint.to_upper_camel_case();
                let scope = ["Item", "Value", "Output"].into_iter().fold(context, |scope, suffix| scope.strip_suffix(suffix).unwrap_or(scope));
                let qualified = if self.names.contains(&name) { format!("{}{name}", scope.strip_suffix(&name).unwrap_or(scope)) } else { name.clone() };
                let slot = (matches!(source.contract, Contract::Output), key);
                self.declared(&name, &qualified, node, |lowering, unique| {
                    lowering.references.insert(slot, Type(Form::Declared(unique.to_owned())).nullable(node.nullable));
                    lowering.body(source, node, unique, &name)
                })
                .nullable(node.nullable)
            }
            _ => self.lower(source, node, hint),
        }
    }

    fn specialize(&mut self, source: Source<'_, 'schema>, family: &str, generic: &str, members: &Members<'schema>) -> Option<Type> {
        let Type(Form::Declared(name)) = self.reference(source, generic, family, Some(family)) else { return None };
        let argument = source.definitions.fields([members]).into_iter().find_map(|(key, node, _)| {
            let concrete = self.lower(source, node, &suffixed(&name, [key]));
            let field = self.declarations.get(&name)?.body.fields()?.iter().find(|field| field.name == key)?;
            field.value.argument(concrete)
        })?;
        Some(Type(Form::Applied { name, argument }))
    }

    fn declare(&mut self, source: Source<'_, 'schema>, node: &Node<'schema>, name: &str, preferred: &str) -> Type {
        let value = self.declared(preferred, name, node, |lowering, unique| lowering.body(source, node, unique, preferred));
        match value.declared().and_then(|own| self.declarations.get(own)).map(|own| &own.body) {
            Some(Body::Alias(inner)) => inner.clone(),
            _ => value,
        }
    }

    fn declared(&mut self, preferred: &str, qualified: &str, node: &Node<'schema>, build: impl FnOnce(&mut Self, &str) -> Body<'schema>) -> Type {
        let word = if qualified.starts_with(char::is_alphabetic) { qualified } else { &format!("Value{qualified}") };
        let name = unique(&mut self.names, word);
        let body = build(self, &name);
        let is_known = self.declarations.get(preferred).is_some_and(|known| known.body == body);
        let name = if is_known {
            self.names.remove(&name);
            preferred.to_owned()
        } else {
            self.declarations.insert(name.clone(), Declaration { description: node.description, is_anonymous: false, body });
            name
        };
        Type(Form::Declared(name))
    }

    fn body(&mut self, source: Source<'_, 'schema>, node: &Node<'schema>, name: &str, preferred: &str) -> Body<'schema> {
        match &node.shape {
            Shape::Words(words) => Body::Words(words.clone()),
            Shape::Union { base, cases } => {
                let cases = cases.iter().map(|case| {
                    let (label, resolved) = (case.label(), source.definitions.resolve(case));
                    let is_tagged = case.shape.fields().into_iter().flat_map(BTreeMap::values).any(|field| matches!(field.shape, Shape::Literal(Value::String(_))));
                    let (variant, shared) = ([name, &label].concat(), [if is_tagged { name } else { preferred }, &label].concat());
                    let value = match (base, &case.shape) {
                        (Some(base), _) => self.declared(&shared, &variant, case, |lowering, unique| Body::Record(lowering.fields(source, unique, iter::once(base).chain(resolved.shape.members())))),
                        (None, Shape::Words(_) | Shape::Record(_) | Shape::Union { .. }) => self.declare(source, case, &variant, &shared),
                        (None, _) => self.lower(source, case, &variant),
                    };
                    Case { name: label, description: case.description, value }
                });
                Body::of(&cases.collect::<Vec<_>>())
            }
            shape => Body::Record(self.fields(source, name, shape.members())),
        }
    }
}
