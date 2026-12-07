use std::str::FromStr;

use crate::id::Id;

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum Target<'a> {
    Internal(Id),
    Namespaced { namespace: &'a str, id: Id },
    Foreign { prefix: &'a str, id: u32 },
}

// Classify bracket contents only; task markup and HTML have different delimiter rules.
pub(crate) fn parse(contents: &str) -> Option<Target<'_>> {
    if let Ok(id) = Id::from_str(contents) {
        return Some(Target::Internal(id));
    }

    if let Some((namespace, rest)) = contents.split_once('/')
        && crate::name::is_valid(namespace)
        && let Ok(id) = Id::from_str(rest)
    {
        return Some(Target::Namespaced { namespace, id });
    }

    if let Some((prefix, rest)) = contents.split_once('-')
        && crate::name::is_valid(prefix)
        && let Ok(id) = rest.parse::<u32>()
    {
        return Some(Target::Foreign { prefix, id });
    }

    None
}
