use core::iter;

use genco::lang::python;
use genco::quote;
use genco::tokens::quoted;
use zirbana_document::contract::Role;

use super::types::{child, docstring, narrowed, spoken, typed, variant};
use crate::declaration::{self, Bindings, Module};
use crate::declaration::schema::{Field, Node, Shape};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn shapes<'read>(read: &'read Bindings<'_>, module: &'read Module<'_>) -> impl Iterator<Item = (Vec<String>, Vec<String>, python::Tokens)> + 'read {
    fn value(field: &Field<'_>, annotation: python::Tokens) -> python::Tokens { if field.nullable { quote!($annotation | None) } else { annotation } }

    fn classes(read: &Bindings<'_>, module: &Module<'_>, node: &Node<'_>, name: &str, form: bool) -> Vec<(Vec<String>, Vec<String>, python::Tokens)> {
        match &node.shape {
            Shape::Record(fields) => {
                let placed = fields.iter().map(|(&key, field)| (key, field, child(name, form && fields.len() == 1 && matches!(field.node.shape, Shape::Record(_)), key))).collect::<Vec<_>>();
                let narrowed = read.narrowed.get(name);
                let frozen = |key: &str, field: &Field<'_>| {
                    let listed = narrowed.into_iter().flatten().any(|set| set.contains(key));
                    let narrows = matches!(&field.node.shape, Shape::Named { name: target, required: _ } if read.narrowed.contains_key(target));
                    listed || narrows || matches!(field.node.role, Some(Role::Attach(_)))
                };
                let stated = |key: &str, field: &Field<'_>, annotation| {
                    let ty = value(field, annotation);
                    let annotated = if frozen(key, field) { quote!($(python::import("typing", "ReadOnly"))[$ty]) } else { ty };
                    if field.required { annotated } else { quote!($(python::import("typing", "NotRequired"))[$annotated]) }
                };
                let summary = declaration::lines(node);
                let (aliases, class) = if fields.keys().all(|key| spoken(key)) {
                    let class = quote! {
                        class $name($(python::import("typing", "TypedDict"))):
                            $(docstring(&summary))
                            $(if !summary.is_empty() && !fields.is_empty() { $['\n'] })
                            $(for (key, field, held) in &placed join ($['\r']) =>
                                $(*key): $(stated(key, field, typed(read, module, Some(module), &field.node, false, held)))
                                $(docstring(declaration::lines(&field.node)))
                            )
                            $(if summary.is_empty() && fields.is_empty() { pass })
                    };
                    (Vec::new(), class)
                } else {
                    let aliases = placed.iter().map(|(_, _, held)| format!("_{held}")).collect::<Vec<_>>();
                    let entries = iter::zip(&placed, &aliases).map(|((key, field, _), alias)| quote!($(quoted(*key)): $(stated(key, field, quote!($alias)))));
                    let class = quote! {
                        $(for ((_, field, held), alias) in iter::zip(&placed, &aliases) join ($['\r']) => type $alias = $(typed(read, module, Some(module), &field.node, false, held)))
                        $name = $(python::import("typing", "TypedDict"))($(quoted(name)), {$(for entry in entries join (, ) => $entry)})
                        $(docstring(&summary))
                    };
                    (aliases, class)
                };
                iter::once((vec![name.to_owned()], aliases, class)).chain(placed.iter().flat_map(|(_, field, held)| classes(read, module, &field.node, held, false))).collect()
            }
            Shape::Union(members) => members.iter().flat_map(|member| classes(read, module, member, &variant(name, member), true)).collect(),
            Shape::List { item, non_empty: _ } => classes(read, module, item, &format!("{name}Item"), false),
            Shape::Map(item) => classes(read, module, item, &format!("{name}Value"), false),
            Shape::Null | Shape::String | Shape::Integer | Shape::Boolean | Shape::Word(_) | Shape::Named { name: _, required: _ } => Vec::new(),
        }
    }

    let held = read.shapes.iter().filter(move |(_, (home, _))| home == module);
    held.flat_map(move |(&name, (_, node))| {
        let fields = node.shape.record();
        let alias = fields.is_none().then(|| {
            let declared = quote! {
                type $name = $(typed(read, module, Some(module), node, false, name))
                $(docstring(declaration::lines(node)))
            };
            (vec![name.to_owned()], Vec::new(), declared)
        });
        let record = fields.zip(read.narrowed.get(name));
        let narrowings = record.into_iter().flat_map(|(fields, listed)| listed.iter().map(move |set| (fields, set))).map(move |(fields, set)| {
            let class = narrowed(name, set.iter().copied());
            let kept = set.iter().filter_map(|key| fields.get_key_value(key));
            let declared = quote! {
                class $(&class)($name):
                    $(for (key, field) in kept join ($['\r']) =>
                        $(*key): $(python::import("typing", "ReadOnly"))[$(value(field, typed(read, module, Some(module), &field.node, false, &child(name, false, key))))]
                    )
            };
            (vec![class], Vec::new(), declared)
        });
        iter::chain(alias, classes(read, module, node, name, false)).chain(narrowings)
    })
}
