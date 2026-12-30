use std::collections::BTreeSet;

use heck::AsUpperCamelCase;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn unique_name(taken: &mut BTreeSet<String>, name: &str) -> String {
    let numbered = |count: usize| match count {
        0 => name.to_owned(),
        count => format!("{name}{}", count + 1),
    };
    let unique = numbered((0..=taken.len()).take_while(|&count| taken.contains(&numbered(count))).count());
    taken.insert(unique.clone());
    unique
}

pub(crate) fn unique_names<'reserved>(reserved: impl IntoIterator<Item = &'reserved str>, names: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut taken = reserved.into_iter().map(str::to_owned).collect();
    names.into_iter().map(|name| unique_name(&mut taken, &name)).collect()
}

pub(crate) fn pascal(word: &str) -> String {
    match AsUpperCamelCase(word).to_string() {
        name if name.is_empty() => "Value".to_owned(),
        name if name.starts_with(char::is_alphabetic) => name,
        name => format!("_{name}"),
    }
}

pub(crate) fn is_identifier(key: &str) -> bool { key.starts_with(|first: char| first.is_ascii_alphabetic()) && key.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_') }
