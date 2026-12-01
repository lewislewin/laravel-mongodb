//! `#[derive(Fill)]`.

use proc_macro2::TokenStream;
use quote::{format_ident, quote, quote_spanned};
use syn::spanned::Spanned;
use syn::{Data, DataStruct, DeriveInput, Fields, LitStr, Path, Type};

pub(crate) fn expand(input: &DeriveInput) -> syn::Result<TokenStream> {
    if !input.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(
            &input.generics,
            "`Fill` doesn't support generics",
        ));
    }
    let mut targets = input
        .attrs
        .iter()
        .filter(|attr| attr.path().is_ident("fills"));
    let (Some(target), None) = (targets.next(), targets.next()) else {
        return Err(syn::Error::new_spanned(
            &input.ident,
            "name the document that `Fill` fills once, such as `#[fills(Post)]`",
        ));
    };
    let document: Path = target.parse_args()?;
    let Data::Struct(DataStruct {
        fields: Fields::Named(fields),
        ..
    }) = &input.data
    else {
        return Err(syn::Error::new_spanned(
            &input.ident,
            "`Fill` requires a struct with named fields",
        ));
    };

    let mut sets = Vec::new();
    for field in &fields.named {
        let ident = field.ident.as_ref().expect("named fields have names");
        let mut target = ident.clone();
        let mut skip = false;
        for attr in field
            .attrs
            .iter()
            .filter(|attr| attr.path().is_ident("fill"))
        {
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("skip") {
                    skip = true;
                    Ok(())
                } else if meta.path.is_ident("field") || meta.path.is_ident("column") {
                    let name: LitStr = meta.value()?.parse()?;
                    target = format_ident!("{}", name.value(), span = name.span());
                    Ok(())
                } else {
                    Err(meta.error("expected `skip` or `field = \"..\"`"))
                }
            })?;
        }
        if skip {
            continue;
        }
        let method = if is_sometimes(&field.ty) {
            quote!(__sometimes)
        } else {
            quote!(__set)
        };
        sets.push(quote_spanned! {field.ty.span()=>
            __values.#method(#document::#target, self.#ident);
        });
    }

    let name = &input.ident;
    Ok(quote! {
        impl ::laravel_mongodb::Fill<#document> for #name {
            fn __fill(self, __values: &mut ::laravel_mongodb::Values<#document>) {
                #(#sets)*
            }
        }
    })
}

fn is_sometimes(ty: &Type) -> bool {
    matches!(ty, Type::Path(path) if path.path.segments.last().is_some_and(|segment| segment.ident == "Sometimes"))
}
