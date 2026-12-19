//! The licence row on an application's page.
//!
//! AppStream stores an SPDX expression, which is a machine handle: `GPL-3.0-or-later` is
//! correct and unreadable. The row therefore names the licence the way its own project does,
//! and keeps the expression itself in the row's tooltip, where the exact id is still one hover
//! away.
//!
//! Only a single, known id becomes a name. An expression — `MIT OR Apache-2.0`, anything with
//! parentheses, an id this table has never seen — is shown exactly as the catalogue wrote it,
//! because a licence *choice* is not one licence name, and inventing a label for it would say
//! something the metadata does not.

use crate::ui::mark;

/// One SPDX id and the words its project uses for it.
///
/// `mark` is the extractor's handle, not a function that does anything at runtime: the labels
/// are data here, and the keyword is what puts them in the catalogue for translation.
const NAMES: &[(&str, &str)] = &[
    (
        "AGPL-3.0-only",
        mark("GNU Affero General Public License v3.0"),
    ),
    (
        "AGPL-3.0-or-later",
        mark("GNU Affero General Public License v3.0 or later"),
    ),
    ("Apache-2.0", mark("Apache License 2.0")),
    ("Artistic-2.0", mark("Artistic License 2.0")),
    ("BSD-2-Clause", mark("BSD 2-Clause License")),
    ("BSD-3-Clause", mark("BSD 3-Clause License")),
    ("CC-BY-3.0", mark("Creative Commons Attribution 3.0")),
    ("CC-BY-4.0", mark("Creative Commons Attribution 4.0")),
    ("CC0-1.0", mark("Creative Commons Zero v1.0 Universal")),
    ("EPL-2.0", mark("Eclipse Public License 2.0")),
    ("EUPL-1.2", mark("European Union Public License 1.2")),
    (
        "GFDL-1.3-or-later",
        mark("GNU Free Documentation License 1.3 or later"),
    ),
    ("GPL-2.0-only", mark("GNU General Public License v2.0")),
    (
        "GPL-2.0-or-later",
        mark("GNU General Public License v2.0 or later"),
    ),
    ("GPL-3.0-only", mark("GNU General Public License v3.0")),
    (
        "GPL-3.0-or-later",
        mark("GNU General Public License v3.0 or later"),
    ),
    ("ISC", mark("ISC License")),
    (
        "LGPL-2.1-only",
        mark("GNU Lesser General Public License v2.1"),
    ),
    (
        "LGPL-2.1-or-later",
        mark("GNU Lesser General Public License v2.1 or later"),
    ),
    (
        "LGPL-3.0-only",
        mark("GNU Lesser General Public License v3.0"),
    ),
    (
        "LGPL-3.0-or-later",
        mark("GNU Lesser General Public License v3.0 or later"),
    ),
    ("MIT", mark("MIT License")),
    ("MPL-2.0", mark("Mozilla Public License 2.0")),
    ("OFL-1.1", mark("SIL Open Font License 1.1")),
    ("Unlicense", mark("Public Domain Unlicense")),
    ("Zlib", mark("zlib License")),
];

/// The name of a licence, or the expression itself when it is not one known licence.
///
/// The result is a message to translate for a known id and plain data for everything else, so
/// the caller looks it up either way: an unknown id is searched, misses, and comes back
/// unchanged.
pub fn label(expression: &str) -> String {
    let single = expression.trim();
    // Anything with a space, a parenthesis or an operator is an expression over licences, and
    // every known id is a bare token, so the shape decides before the table is consulted.
    if single.is_empty()
        || single.contains(' ')
        || single.contains('(')
        || single.contains("OR")
        || single.contains("AND")
    {
        return single.to_string();
    }
    NAMES
        .iter()
        .find(|(id, _)| id.eq_ignore_ascii_case(single))
        .map_or_else(|| single.to_string(), |(_, name)| name.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_known_id_becomes_its_licence_name() {
        assert_eq!(
            label("GPL-3.0-or-later"),
            "GNU General Public License v3.0 or later"
        );
        assert_eq!(label("mit"), "MIT License");
        assert_eq!(label(" MPL-2.0 "), "Mozilla Public License 2.0");
    }

    #[test]
    fn an_expression_is_the_expression() {
        // A choice or a combination is not one licence, and no label of ours may claim it is.
        for expression in [
            "MIT OR Apache-2.0",
            "GPL-3.0-or-later AND LGPL-2.1-only",
            "(MIT OR CC0-1.0)",
            "LicenseRef-UFLinux",
            "NOASSERTION",
            "",
        ] {
            assert_eq!(label(expression), expression.trim());
        }
    }

    #[test]
    fn every_known_id_gets_a_name() {
        // The point of the row is that the person reading it does not need the id.
        for (id, name) in NAMES {
            assert_eq!(&label(id), name, "{id} does not resolve to its name");
        }
    }
}
