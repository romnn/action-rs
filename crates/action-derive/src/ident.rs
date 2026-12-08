//! Rust identifiers for the input names of an action manifest.
//!
//! An input name may contain characters Rust does not allow in identifiers, so a name is reduced
//! to identifier characters, converted to the item's conventional case, and kept clear of
//! keywords.

use heck::{ToSnakeCase, ToUpperCamelCase};
use proc_macro2::Span;

/// Returns the `snake_case` accessor function for input `name`.
pub fn accessor(name: &str) -> syn::Ident {
    ident(&cased(name, ToSnakeCase::to_snake_case), "input_")
}

/// Returns the `UpperCamelCase` enum variant for input `name`.
pub fn variant(name: &str) -> syn::Ident {
    ident(
        &cased(name, ToUpperCamelCase::to_upper_camel_case),
        "Input_",
    )
}

/// Converts `name` to a case, keeping only identifier characters and a leading `_`.
fn cased(name: &str, case: impl Fn(&str) -> String) -> String {
    // Characters Rust does not allow in an identifier separate words.
    let words: String = name
        .chars()
        .map(|c| {
            if unicode_ident::is_xid_continue(c) {
                c
            } else {
                ' '
            }
        })
        .collect();
    let cased = case(&words);
    if name.starts_with('_') {
        format!("_{cased}")
    } else {
        cased
    }
}

/// Builds an identifier from a cased name, using `fallback` for a name without any letters.
///
/// The fallback ends in `_`, which case conversion never produces, so only another name without
/// letters can clash with it.
///
/// A name that cannot start an identifier, such as one starting with a digit, gets a leading `_`.
/// Keywords become raw identifiers, except the four that cannot, which get a trailing `_`.
fn ident(name: &str, fallback: &str) -> syn::Ident {
    let name = match name.chars().next() {
        None => fallback.to_owned(),
        Some(_) if name.chars().all(|c| c == '_') => fallback.to_owned(),
        Some(first) if unicode_ident::is_xid_start(first) || first == '_' => name.to_owned(),
        Some(_) => format!("_{name}"),
    };
    // `name` now starts with an identifier start or `_` and continues with identifier characters,
    // so neither constructor panics.
    if matches!(name.as_str(), "crate" | "self" | "super" | "Self") {
        syn::Ident::new(&format!("{name}_"), Span::call_site())
    } else if is_keyword(&name) {
        syn::Ident::new_raw(&name, Span::call_site())
    } else {
        syn::Ident::new(&name, Span::call_site())
    }
}

/// Reports whether `name` is a strict or reserved keyword in any Rust edition.
fn is_keyword(name: &str) -> bool {
    matches!(
        name,
        "as" | "async"
            | "await"
            | "break"
            | "const"
            | "continue"
            | "crate"
            | "dyn"
            | "else"
            | "enum"
            | "extern"
            | "false"
            | "fn"
            | "for"
            | "gen"
            | "if"
            | "impl"
            | "in"
            | "let"
            | "loop"
            | "match"
            | "mod"
            | "move"
            | "mut"
            | "pub"
            | "ref"
            | "return"
            | "self"
            | "Self"
            | "static"
            | "struct"
            | "super"
            | "trait"
            | "true"
            | "type"
            | "unsafe"
            | "use"
            | "where"
            | "while"
            | "abstract"
            | "become"
            | "box"
            | "do"
            | "final"
            | "macro"
            | "override"
            | "priv"
            | "try"
            | "typeof"
            | "unsized"
            | "virtual"
            | "yield"
    )
}

#[cfg(test)]
mod tests {
    use similar_asserts::assert_eq as sim_assert_eq;

    #[test]
    fn accessor() {
        // Case and separators
        sim_assert_eq!(super::accessor("my-input").to_string(), "my_input");
        sim_assert_eq!(super::accessor("my input").to_string(), "my_input");
        sim_assert_eq!(
            super::accessor("registryToken").to_string(),
            "registry_token"
        );
        sim_assert_eq!(super::accessor("_private").to_string(), "_private");

        // Names that cannot start an identifier or have no letters
        sim_assert_eq!(super::accessor("2fa").to_string(), "_2fa");
        sim_assert_eq!(super::accessor("--").to_string(), "input_");
        sim_assert_eq!(super::accessor("_").to_string(), "input_");
        sim_assert_eq!(super::accessor("x²").to_string(), "x");

        // Keywords, including `gen` of the 2024 edition
        sim_assert_eq!(super::accessor("type").to_string(), "r#type");
        sim_assert_eq!(super::accessor("gen").to_string(), "r#gen");
        sim_assert_eq!(super::accessor("self").to_string(), "self_");
    }

    #[test]
    fn variant() {
        sim_assert_eq!(super::variant("my-input").to_string(), "MyInput");
        sim_assert_eq!(super::variant("err").to_string(), "Err");
        sim_assert_eq!(super::variant("self").to_string(), "Self_");
        sim_assert_eq!(super::variant("2fa").to_string(), "_2fa");
        sim_assert_eq!(super::variant("").to_string(), "Input_");
    }
}
