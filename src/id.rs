//! Namespace-scoped task identifiers, independent of workspace orchestration.

use crate::errors::Error;
use std::fmt::Display;
use std::str::FromStr;

/// A human-readable task identifier (`tsk-N`). Always namespace-scoped: the
/// integer N has no meaning without the namespace it was minted in.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct Id(pub u32);

impl FromStr for Id {
    type Err = Error;
    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        let upper = s.to_uppercase();
        let s = upper
            .trim()
            .strip_prefix("TSK-")
            .ok_or(Self::Err::Parse(format!("expected tsk- prefix. Got {s}")))?;
        Ok(Self(s.parse()?))
    }
}

impl Display for Id {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "tsk-{}", self.0)
    }
}

impl From<u32> for Id {
    fn from(v: u32) -> Self {
        Id(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::num::IntErrorKind;

    #[test]
    fn parse_valid_ids() {
        for (input, value) in [
            ("tsk-0", 0),
            ("TSK-1", 1),
            ("TsK-00042", 42),
            ("\u{2003}tsk-7\n", 7),
            ("tsk-+8", 8),
            ("tsk-4294967295", u32::MAX),
        ] {
            assert_eq!(input.parse::<Id>().unwrap(), Id(value), "{input:?}");
        }
    }

    #[test]
    fn preserve_prefix_errors() {
        for input in ["", "1", "other-1", "tsk", "tsk -1", "tsk_1", " \tBAD-1\n"] {
            let error = input.parse::<Id>().unwrap_err();
            let Error::Parse(message) = &error else {
                panic!("unexpected error: {error:?}");
            };
            assert_eq!(message, &format!("expected tsk- prefix. Got {input}"));
            assert_eq!(
                error.to_string(),
                format!("General parsing error: {message}")
            );
        }
    }

    #[test]
    fn preserve_integer_errors() {
        for (input, kind, message) in [
            (
                "tsk-",
                IntErrorKind::Empty,
                "cannot parse integer from empty string",
            ),
            (
                "tsk- 1",
                IntErrorKind::InvalidDigit,
                "invalid digit found in string",
            ),
            (
                "tsk--1",
                IntErrorKind::InvalidDigit,
                "invalid digit found in string",
            ),
            (
                "tsk-１",
                IntErrorKind::InvalidDigit,
                "invalid digit found in string",
            ),
            (
                "tsk-4294967296",
                IntErrorKind::PosOverflow,
                "number too large to fit in target type",
            ),
        ] {
            let error = input.parse::<Id>().unwrap_err();
            let Error::ParseId(integer) = &error else {
                panic!("unexpected error: {error:?}");
            };
            assert_eq!(integer.kind(), &kind, "{input:?}");
            assert_eq!(error.to_string(), format!("Unable to parse id: {message}"));
        }
    }

    #[test]
    fn preserve_value_traits() {
        fn traits<T: Clone + Copy + Eq + std::hash::Hash + Ord>() {}
        traits::<Id>();

        assert_eq!(Id::from(42).0, 42);
        assert_eq!(Id(42).to_string(), "tsk-42");
        assert_eq!(format!("{:?}", Id(42)), "Id(42)");
        assert!(Id(2) < Id(10));
    }
}
