//! File and folder name rules.
//!
//! * Names are stored in NFC ([`normalize_name`]).
//! * Sibling uniqueness compares [`name_key`]: `NFC(default_case_fold(NFC(name)))`, using the
//!   *default* (locale-independent, full) Unicode case folding. Consequences:
//!   - `Straße`, `STRASSE` and `strasse` collide (ß and ẞ fold to `ss`);
//!   - `Σ`, `σ` and `ς` collide (final sigma folds to σ);
//!   - precomposed `é` (U+00E9) and `e` + U+0301 collide (NFC first);
//!   - Turkish dotless/dotted i are **not** tailored: `I` folds to `i`, `İ` (U+0130) folds to
//!     `i` + U+0307 (distinct from `i`), and `ı` (U+0131) has no folding (distinct from `i`).
//! * [`NAME_KEY_VERSION`] identifies the Unicode tables used; changing it requires a migration
//!   recomputing stored keys that reports new collisions.

use caseless::Caseless;
use unicode_normalization::UnicodeNormalization;

use crate::error::NameError;

/// Maximum name length in bytes (UTF-8, after NFC normalization).
pub const MAX_NAME_BYTES: usize = 255;

/// Unicode versions of the case-folding (`caseless`) and normalization
/// (`unicode-normalization`) tables behind [`name_key`]. Recorded in
/// `schema_meta.name_key_version`.
pub const NAME_KEY_VERSION: &str = "casefold-16.0.0+nfc-18.0.0";

/// Validate `name` and return its stored (NFC) form.
///
/// Rejects: empty names, names longer than [`MAX_NAME_BYTES`] after NFC, `/`, NUL, control
/// characters U+0000–U+001F and U+007F, and the names `.` and `..`.
pub fn normalize_name(name: &str) -> Result<String, NameError> {
    if name.is_empty() {
        return Err(NameError::Empty);
    }
    for c in name.chars() {
        match c {
            '/' => return Err(NameError::Slash),
            '\0' => return Err(NameError::Nul),
            '\u{1}'..='\u{1f}' | '\u{7f}' => return Err(NameError::ControlChar(c as u32)),
            _ => {}
        }
    }
    let nfc: String = name.nfc().collect();
    if nfc.len() > MAX_NAME_BYTES {
        return Err(NameError::TooLong {
            max: MAX_NAME_BYTES,
        });
    }
    if nfc == "." || nfc == ".." {
        return Err(NameError::DotName);
    }
    Ok(nfc)
}

/// Validate without keeping the normalized form.
pub fn validate_name(name: &str) -> Result<(), NameError> {
    normalize_name(name).map(drop)
}

/// Case- and normalization-insensitive comparison key: `NFC(default_case_fold(NFC(name)))`.
pub fn name_key(name: &str) -> String {
    name.nfc().default_case_fold().nfc().collect()
}

/// Insert ` (suffix)` before the extension: `report.pdf` → `report (suffix).pdf`.
///
/// The extension starts at the last dot, unless the name starts with a dot (`.bashrc` →
/// `.bashrc (suffix)`) or the dot is the last character. If the result would exceed
/// [`MAX_NAME_BYTES`], the stem is truncated at a character boundary. The result is NFC.
pub fn with_suffix(name: &str, suffix: &str) -> String {
    let insert = format!(" ({suffix})");
    let (mut stem, mut ext) = split_ext(name);
    if insert.len() + ext.len() >= MAX_NAME_BYTES {
        (stem, ext) = (name, "");
    }
    let budget = MAX_NAME_BYTES.saturating_sub(insert.len() + ext.len());
    if stem.len() > budget {
        let mut cut = budget;
        while !stem.is_char_boundary(cut) {
            cut -= 1;
        }
        stem = &stem[..cut];
    }
    format!("{stem}{insert}{ext}").nfc().collect()
}

/// Auto-rename for conflicts: `name (n).ext`.
pub fn numbered(name: &str, n: u32) -> String {
    with_suffix(name, &n.to_string())
}

/// Split into `(stem, ".ext")` per the suffix rule of [`with_suffix`].
fn split_ext(name: &str) -> (&str, &str) {
    if name.starts_with('.') {
        return (name, "");
    }
    match name.rfind('.') {
        Some(i) if i + 1 < name.len() => name.split_at(i),
        _ => (name, ""),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_key_version_matches_tables() {
        let (a, b, c) = caseless::UNICODE_VERSION;
        let (x, y, z) = unicode_normalization::UNICODE_VERSION;
        assert_eq!(
            NAME_KEY_VERSION,
            format!("casefold-{a}.{b}.{c}+nfc-{x}.{y}.{z}")
        );
    }

    #[test]
    fn golden_casefold() {
        // (input, expected key)
        let table: &[(&str, &str)] = &[
            ("Straße", "strasse"),
            ("STRASSE", "strasse"),
            ("strasse", "strasse"),
            ("STRAẞE", "strasse"),
            ("ΣΊΣΥΦΟΣ", "σίσυφοσ"),
            ("σίσυφος", "σίσυφοσ"),
            ("Σ", "σ"),
            ("ς", "σ"),
            // NFD input folds to the same key as NFC.
            ("Caf\u{0065}\u{0301}", "caf\u{00e9}"),
            ("CAF\u{00c9}", "caf\u{00e9}"),
            // Turkish: default folding is not tailored.
            ("I", "i"),
            ("İ", "i\u{0307}"),
            ("ı", "ı"),
            ("Ǆ", "ǆ"),
            ("ﬁ", "fi"),
            ("Report.PDF", "report.pdf"),
        ];
        for (input, expected) in table {
            assert_eq!(name_key(input), *expected, "name_key({input:?})");
        }
        assert_eq!(name_key("Straße"), name_key("STRASSE"));
        assert_ne!(name_key("İ"), name_key("i"));
        assert_ne!(name_key("ı"), name_key("i"));
    }

    #[test]
    fn normalizes_to_nfc() {
        assert_eq!(normalize_name("e\u{0301}.txt").unwrap(), "\u{00e9}.txt");
        assert_eq!(normalize_name("Straße").unwrap(), "Straße");
        assert_eq!(normalize_name(" spaced ").unwrap(), " spaced ");
    }

    #[test]
    fn invalid() {
        assert_eq!(normalize_name(""), Err(NameError::Empty));
        assert_eq!(normalize_name("a/b"), Err(NameError::Slash));
        assert_eq!(normalize_name("a\0b"), Err(NameError::Nul));
        assert_eq!(normalize_name("a\nb"), Err(NameError::ControlChar(0x0a)));
        assert_eq!(normalize_name("\u{1f}"), Err(NameError::ControlChar(0x1f)));
        assert_eq!(normalize_name("a\u{7f}"), Err(NameError::ControlChar(0x7f)));
        assert_eq!(normalize_name("."), Err(NameError::DotName));
        assert_eq!(normalize_name(".."), Err(NameError::DotName));
        assert!(normalize_name("...").is_ok());
        assert!(normalize_name(".hidden").is_ok());
        assert!(normalize_name("\u{80}").is_ok());
        let max = "a".repeat(MAX_NAME_BYTES);
        assert!(normalize_name(&max).is_ok());
        assert_eq!(
            normalize_name(&format!("{max}a")),
            Err(NameError::TooLong {
                max: MAX_NAME_BYTES
            })
        );
        // Length is measured in UTF-8 bytes: 128 × 'é' = 256 bytes.
        assert!(normalize_name(&"é".repeat(128)).is_err());
        // NFD input that fits only after composition is accepted.
        assert!(normalize_name(&"e\u{0301}".repeat(127)).is_ok());
        assert!(validate_name("ok.txt").is_ok());
    }

    #[test]
    fn suffix() {
        assert_eq!(numbered("report.pdf", 1), "report (1).pdf");
        assert_eq!(numbered("archive.tar.gz", 2), "archive.tar (2).gz");
        assert_eq!(numbered("README", 3), "README (3)");
        assert_eq!(numbered(".bashrc", 1), ".bashrc (1)");
        assert_eq!(numbered(".config.toml", 1), ".config.toml (1)");
        assert_eq!(numbered("trailing.", 1), "trailing. (1)");
        assert_eq!(
            with_suffix("notes.md", "conflict laptop 2026-12-22"),
            "notes (conflict laptop 2026-12-22).md"
        );
        // Truncation keeps the result within the byte limit and on a char boundary.
        let long = format!("{}.txt", "é".repeat(130));
        let out = numbered(&long, 12);
        assert!(out.len() <= MAX_NAME_BYTES);
        assert!(out.ends_with(" (12).txt"));
        assert!(normalize_name(&out).is_ok());
        let long_ext = format!("a.{}", "x".repeat(300));
        assert!(numbered(&long_ext, 1).len() <= MAX_NAME_BYTES);
    }
}
