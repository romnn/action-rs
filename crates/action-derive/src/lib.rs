//! Derive macro for `action_core::Parse`, generated from an action's `action.yml` manifest.
//!
//! Use it through `action-core` with its `derive` feature, which re-exports [`Action`].

mod ident;

use action_model::Manifest;
use proc_macro2::TokenStream;
use quote::quote;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

fn resolve_path(path: impl AsRef<Path>) -> PathBuf {
    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| ".".into()));
    if root.join(path.as_ref()).exists() {
        root.join(path.as_ref())
    } else {
        root.join("src/").join(path.as_ref())
    }
}

fn quote_option<T: quote::ToTokens>(value: Option<&T>) -> TokenStream {
    if let Some(v) = value {
        quote! { ::core::option::Option::Some(#v) }
    } else {
        quote! { ::core::option::Option::None }
    }
}

fn manifest_path(attr: &syn::Attribute) -> syn::Result<syn::LitStr> {
    match &attr.meta {
        syn::Meta::NameValue(syn::MetaNameValue {
            value:
                syn::Expr::Lit(syn::ExprLit {
                    lit: syn::Lit::Str(path),
                    ..
                }),
            ..
        }) => Ok(path.clone()),
        syn::Meta::NameValue(syn::MetaNameValue { value, .. }) => Err(syn::Error::new_spanned(
            value,
            "action attribute must be a literal string",
        )),
        meta => Err(syn::Error::new_spanned(
            meta,
            r#"action attribute must be of the form `action = "..."`"#,
        )),
    }
}

/// Derives `action_core::Parse` and typed input accessors from an action manifest.
///
/// The struct names its manifest with `#[action = "PATH"]`, resolved relative to the crate root
/// and then to its `src/` directory.
/// For a struct `MyAction`, the derive generates:
///
/// - a documented `MyActionInput` enum with one variant per input of the manifest;
/// - an `action_core::Parse` implementation that reads every input from an environment;
/// - an `inputs()` associated function and `NAME`, `DESCRIPTION` and `AUTHOR` associated constants,
///   where `AUTHOR` is `None` for a manifest without one;
/// - one associated function per input that reads its value from an `action_core::env::Read` and
///   parses it as any `action_core::input::Parse` type, as in
///   `MyAction::dry_run::<bool>(&OsEnv)`.
///
/// Values are what the environment holds, without falling back to the defaults of the manifest,
/// which `inputs()` lists as they are declared.
/// Changing the manifest rebuilds the crate.
///
/// An input's variant is its name in `UpperCamelCase` and its function its name in `snake_case`,
/// so `registry-token` becomes `RegistryToken` and `registry_token()`.
/// Characters Rust does not allow in identifiers separate words, and a name starting with a digit
/// gets a leading `_`.
/// A keyword becomes a raw identifier such as `r#type`, except `crate`, `self`, `super` and `Self`,
/// which get a trailing `_`.
///
/// A missing or malformed attribute, a manifest that cannot be read or parsed, and inputs whose
/// variant or function clashes with another input's, with `inputs()`, or with the `parse`,
/// `parse_from` or `default` method its type gets from `action_core::Parse` or `Default` are
/// compile errors.
#[proc_macro_derive(Action, attributes(action))]
pub fn action_derive(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    let ast = syn::parse_macro_input!(input as syn::DeriveInput);
    expand(&ast)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

fn expand(ast: &syn::DeriveInput) -> syn::Result<TokenStream> {
    let struct_name = &ast.ident;
    let (impl_generics, ty_generics, where_clause) = ast.generics.split_for_impl();

    let paths = ast
        .attrs
        .iter()
        .filter(|attr| attr.path().is_ident("action"))
        .map(manifest_path)
        .collect::<syn::Result<Vec<_>>>()?;
    let path = paths.into_iter().next().ok_or_else(|| {
        syn::Error::new_spanned(
            struct_name,
            r#"a path to an action manifest (action.yml) file needs to be provided with the #[action = "PATH"] attribute"#,
        )
    })?;
    let manifest_path = std::path::absolute(resolve_path(path.value()))
        .map_err(|err| syn::Error::new_spanned(&path, err))?;
    let manifest = Manifest::from_path(&manifest_path)
        .map_err(|err| syn::Error::new_spanned(&path, error_chain(&err)))?;
    check_generated_names(&manifest, &path)?;

    let input_enum_variants: Vec<_> = manifest
        .inputs
        .keys()
        .map(|name| {
            let variant = ident::variant(name);
            let doc = format!("The `{name}` input.");
            quote! {
                #[doc = #doc]
                #variant
            }
        })
        .collect();

    let input_enum_matches: Vec<_> = manifest
        .inputs
        .keys()
        .map(|name| {
            let variant = ident::variant(name);
            quote! { #name => ::core::result::Result::Ok(Self::#variant) }
        })
        .collect();

    let input_enum_ident = quote::format_ident!("{}Input", struct_name);
    let input_enum_doc = format!("Inputs of `{struct_name}`, as declared in its action manifest.");
    let input_enum = quote! {
        #[doc = #input_enum_doc]
        #[derive(Debug, Hash, PartialEq, Eq, Clone, Copy)]
        pub enum #input_enum_ident {
            #(#input_enum_variants,)*
        }

        impl ::core::str::FromStr for #input_enum_ident {
            type Err = ();
            fn from_str(input: &str) -> ::core::result::Result<Self, ()> {
                match input {
                    #(#input_enum_matches,)*
                    _  => ::core::result::Result::Err(()),
                }
            }
        }
    };

    let parse_impl = quote! {
        impl #impl_generics ::action_core::Parse for #struct_name #ty_generics #where_clause {
            type Input = #input_enum_ident;

            fn parse_from<E: ::action_core::env::Read>(
                env: &E,
            ) -> ::std::collections::HashMap<Self::Input, ::core::option::Option<::std::string::String>> {
                Self::inputs().keys().filter_map(|name| {
                    let ::core::result::Result::Ok(value) =
                        ::action_core::input::ParseInput::parse_input::<::std::string::String>(env, name);
                    match ::core::str::FromStr::from_str(name) {
                        ::core::result::Result::Ok(variant) => {
                            ::core::option::Option::Some((variant, value))
                        }
                        ::core::result::Result::Err(()) => ::core::option::Option::None,
                    }
                }).collect()
            }
        }
    };

    let input_impl_methods = input_impl_methods(&manifest);
    let input_impl = quote! {
        impl #impl_generics #struct_name #ty_generics #where_clause {
            #input_impl_methods
        }
    };

    // Cargo rebuilds a crate only for the files the compiler read, and including the manifest makes
    // it one of them.
    let manifest_path = manifest_path.to_string_lossy();
    let track_manifest = quote! {
        const _: &[u8] = ::core::include_bytes!(#manifest_path);
    };

    Ok(quote! {
        #track_manifest
        #input_enum
        #input_impl
        #parse_impl
    })
}

/// Renders `err` followed by each of its causes, separated by `: `.
fn error_chain(err: &dyn std::error::Error) -> String {
    let mut message = err.to_string();
    let mut source = err.source();
    while let Some(cause) = source {
        message = format!("{message}: {cause}");
        source = cause.source();
    }
    message
}

/// Rejects an input whose generated accessor or enum variant clashes with another generated item.
fn check_generated_names(manifest: &Manifest, path: &syn::LitStr) -> syn::Result<()> {
    // Accessors are `snake_case`, so only these functions can clash with them.
    // An accessor named like a trait method would shadow it in calls such as `MyAction::parse()`.
    let mut accessors: HashMap<String, String> = [
        ("inputs", "the generated `inputs`"),
        ("parse", "`action_core::Parse::parse`"),
        ("parse_from", "`action_core::Parse::parse_from`"),
        ("default", "`Default::default`"),
    ]
    .into_iter()
    .map(|(item, owner)| (item.to_string(), owner.to_string()))
    .collect();
    let mut variants = HashMap::new();
    // Sorted, so the error names the same pair of inputs on every build.
    let mut names: Vec<&String> = manifest.inputs.keys().collect();
    names.sort();
    for name in names {
        for (generated, taken) in [
            (ident::accessor(name).to_string(), &mut accessors),
            (ident::variant(name).to_string(), &mut variants),
        ] {
            if let Some(other) = taken.insert(generated.clone(), format!("input `{name}`")) {
                return Err(syn::Error::new_spanned(
                    path,
                    format!("input `{name}` generates `{generated}`, which clashes with {other}"),
                ));
            }
        }
    }
    Ok(())
}

fn input_impl_methods(manifest: &Manifest) -> TokenStream {
    let Manifest {
        name,
        description,
        author,
        ..
    } = manifest;
    let author = quote_option(author.as_ref());

    let derived_methods: TokenStream = manifest
        .inputs
        .keys()
        .map(|name| {
            let fn_name = ident::accessor(name);
            let doc = format!(
                "Parses the trimmed `{name}` input of `env` as `T`, or returns `Ok(None)` when it \
                 is unset or blank."
            );
            quote! {
                #[doc = #doc]
                pub fn #fn_name<T>(env: &impl ::action_core::env::Read) -> ::core::result::Result<
                    ::core::option::Option<T>,
                    <T as ::action_core::input::Parse>::Error,
                >
                where T: ::action_core::input::Parse {
                    ::action_core::input::ParseInput::parse_input::<T>(env, #name)
                }
            }
        })
        .collect();

    let inputs: Vec<_> = manifest
        .inputs
        .iter()
        .map(|(name, input)| {
            let description = quote_option(input.description.as_ref());
            let deprecation_message = quote_option(input.deprecation_message.as_ref());
            let r#default = quote_option(input.default.as_ref());
            let required = quote_option(input.required.as_ref());
            quote! {
                (#name, ::action_core::input::Input {
                    description: #description,
                    deprecation_message: #deprecation_message,
                    default: #r#default,
                    required: #required,
                })
            }
        })
        .collect();

    quote! {
        /// Inputs of this action.
        pub fn inputs() -> ::std::collections::HashMap<
            &'static str, ::action_core::input::Input<'static>
        > {
            static INPUTS: &[(&str, ::action_core::input::Input<'static>)] = &[
                #(#inputs,)*
            ];
            INPUTS.iter().cloned().collect()
        }

        /// Name of this action.
        pub const NAME: &str = #name;

        /// Description of this action.
        pub const DESCRIPTION: &str = #description;

        /// Author of this action, when its manifest names one.
        pub const AUTHOR: ::core::option::Option<&str> = #author;

        #derived_methods
    }
}

#[cfg(test)]
mod tests {
    use quote::quote;

    /// Cargo rebuilds the crate when a file its code includes changes.
    #[test]
    fn includes_the_manifest() {
        let manifest = "../action-core/examples/myaction.yml";
        let ast = syn::parse_quote! {
            #[action = #manifest]
            struct MyAction;
        };
        let generated = super::expand(&ast).expect("expand the derive").to_string();

        let path = std::path::absolute(manifest).expect("absolute manifest path");
        let path = path.to_str().expect("utf-8 manifest path");
        let include = quote! { ::core::include_bytes!(#path) }.to_string();
        assert!(generated.contains(&include), "{include} in {generated}");
    }
}
