//! Derive macro for `action_core::Parse`, generated from an action's `action.yml` manifest.
//!
//! Use it through `action-core` with its `derive` feature, which re-exports [`Action`].

mod ident;
mod manifest;

use manifest::Manifest;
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
        quote! { Some(#v) }
    } else {
        quote! { None }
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
/// - an `action_core::Parse` implementation that reads every input from the environment;
/// - an `inputs()` associated function and `NAME`, `DESCRIPTION` and `AUTHOR` associated constants,
///   where `AUTHOR` is `None` for a manifest without one;
/// - one associated function per input that parses its value as any `action_core::input::Parse`
///   type.
///
/// A missing or malformed attribute, a manifest that cannot be read or parsed, and inputs whose
/// generated names clash with each other or with the items above are compile errors.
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
    let manifest = Manifest::from_action_yml(resolve_path(path.value()))
        .map_err(|err| syn::Error::new_spanned(&path, err))?;
    check_generated_names(&manifest, &path)?;

    let input_enum_variants: Vec<_> = manifest
        .inputs
        .keys()
        .map(|name| {
            let variant = ident::str_to_enum_variant(name);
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
            let variant = ident::str_to_enum_variant(name);
            quote! { #name => Ok(Self::#variant) }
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

        impl std::str::FromStr for #input_enum_ident {
            type Err = ();
            fn from_str(input: &str) -> Result<Self, Self::Err> {
                match input {
                    #(#input_enum_matches,)*
                    _  => Err(()),
                }
            }
        }
    };

    let parse_impl = quote! {
        impl #impl_generics ::action_core::Parse for #struct_name #ty_generics #where_clause {
            type Input = #input_enum_ident;

            fn parse_from<E: ::action_core::env::Read>(env: &E) -> std::collections::HashMap<Self::Input, Option<String>> {
                Self::inputs().iter().filter_map(|(name, input)| {
                    let ::core::result::Result::Ok(value) =
                        ::action_core::input::ParseInput::parse_input::<String>(env, name);
                    let default = input.default.map(|s| s.to_string());
                    match std::str::FromStr::from_str(&name) {
                        Ok(variant) => Some((variant, value.or(default))),
                        Err(_) => None,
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

    Ok(quote! {
        #input_enum
        #input_impl
        #parse_impl
    })
}

/// Rejects an input whose generated accessor or enum variant clashes with another generated item.
fn check_generated_names(manifest: &Manifest, path: &syn::LitStr) -> syn::Result<()> {
    let mut accessors: HashMap<String, String> = ["inputs", "NAME", "DESCRIPTION", "AUTHOR"]
        .into_iter()
        .map(|item| (item.to_string(), format!("the generated `{item}`")))
        .collect();
    let mut variants = HashMap::new();
    // Sorted, so the error names the same pair of inputs on every build.
    let mut names: Vec<&String> = manifest.inputs.keys().collect();
    names.sort();
    for name in names {
        for (generated, taken) in [
            (ident::parse_str(name).to_string(), &mut accessors),
            (ident::str_to_enum_variant(name).to_string(), &mut variants),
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
            let fn_name = ident::parse_str(name);
            let doc = format!(
                "Parses the `{name}` input as `T`, or returns `Ok(None)` when it is unset or empty."
            );
            quote! {
                #[doc = #doc]
                pub fn #fn_name<T>() -> Result<Option<T>, <T as ::action_core::input::Parse>::Error>
                where T: ::action_core::input::Parse {
                    let env = ::action_core::env::OsEnv::default();
                    ::action_core::input::ParseInput::parse_input::<T>(&env, #name)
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
            static inputs: &'static [(&'static str, ::action_core::input::Input<'static>)] = &[
                #(#inputs,)*
            ];
            inputs.iter().cloned().collect()
        }

        /// Name of this action.
        pub const NAME: &str = #name;

        /// Description of this action.
        pub const DESCRIPTION: &str = #description;

        /// Author of this action, when its manifest names one.
        pub const AUTHOR: Option<&str> = #author;

        #derived_methods
    }
}
