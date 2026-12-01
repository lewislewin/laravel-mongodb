//! Procedural macros for `laravel-mongodb`. Depend on `laravel-mongodb`, which re-exports them.

use proc_macro::TokenStream;

mod document;
mod fill;
mod names;

/// See `laravel_mongodb::document`.
#[proc_macro_attribute]
pub fn document(args: TokenStream, input: TokenStream) -> TokenStream {
    document::expand(args.into(), input.into())
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// See `laravel_mongodb::Fill`.
#[proc_macro_derive(Fill, attributes(fills, fill))]
pub fn fill(input: TokenStream) -> TokenStream {
    let input = syn::parse_macro_input!(input as syn::DeriveInput);
    fill::expand(&input)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}
