//! `#[document]`.

use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::parse::Parser;
use syn::punctuated::Punctuated;
use syn::{
    Attribute, Data, DataStruct, DeriveInput, Fields, GenericArgument, Ident, LitBool, LitInt,
    LitStr, Meta, PathArguments, Token, Type,
};

use crate::names::{plural, snake};

#[derive(Default)]
struct Options {
    collection: Option<String>,
    connection: Option<String>,
    route_parameter: Option<String>,
    soft_deletes: bool,
    partial: bool,
    embedded: bool,
    serialize: bool,
    indexes: Vec<CompoundIndex>,
}

struct CompoundIndex {
    keys: Vec<LitStr>,
    unique: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Storage {
    Value,
    Serde,
    Skip,
}

struct FieldIndex {
    direction: i32,
    unique: bool,
    sparse: bool,
    expire_after: Option<u64>,
}

struct DocField {
    ident: Ident,
    name: String,
    ty: Type,
    stored: String,
    key: bool,
    storage: Storage,
    default: bool,
    index: Option<FieldIndex>,
}

fn parse_options(args: TokenStream) -> syn::Result<Options> {
    let mut options = Options {
        serialize: true,
        ..Options::default()
    };
    let metas = Punctuated::<Meta, Token![,]>::parse_terminated.parse2(args)?;
    for meta in metas {
        let path = meta.path().clone();
        let name = path
            .get_ident()
            .map(ToString::to_string)
            .unwrap_or_default();
        match (name.as_str(), &meta) {
            ("collection" | "connection" | "route_parameter", Meta::NameValue(value)) => {
                let syn::Expr::Lit(syn::ExprLit {
                    lit: syn::Lit::Str(text),
                    ..
                }) = &value.value
                else {
                    return Err(syn::Error::new_spanned(&value.value, "expected a string"));
                };
                let text = Some(text.value());
                match name.as_str() {
                    "collection" => options.collection = text,
                    "connection" => options.connection = text,
                    _ => options.route_parameter = text,
                }
            }
            ("serialize", Meta::NameValue(value)) => {
                let syn::Expr::Lit(syn::ExprLit {
                    lit: syn::Lit::Bool(LitBool { value, .. }),
                    ..
                }) = &value.value
                else {
                    return Err(syn::Error::new_spanned(
                        &value.value,
                        "expected `true` or `false`",
                    ));
                };
                options.serialize = *value;
            }
            ("soft_deletes", Meta::Path(_)) => options.soft_deletes = true,
            ("embedded", Meta::Path(_)) => options.embedded = true,
            ("partial", Meta::Path(_)) => options.partial = true,
            ("index" | "unique_index", Meta::List(list)) => {
                let keys = Punctuated::<LitStr, Token![,]>::parse_terminated
                    .parse2(list.tokens.clone())?;
                if keys.is_empty() {
                    return Err(syn::Error::new_spanned(list, "name the index's fields"));
                }
                options.indexes.push(CompoundIndex {
                    keys: keys.into_iter().collect(),
                    unique: name == "unique_index",
                });
            }
            _ => {
                return Err(syn::Error::new_spanned(
                    meta,
                    "expected `collection = \"..\"`, `connection = \"..\"`, `route_parameter = \"..\"`, \
                     `soft_deletes`, `partial`, `embedded`, `serialize = false`, `index(..)` or `unique_index(..)`",
                ));
            }
        }
    }
    Ok(options)
}

fn last_segment(ty: &Type) -> Option<&syn::PathSegment> {
    match ty {
        Type::Path(path) => path.path.segments.last(),
        _ => None,
    }
}

fn is_named(ty: &Type, name: &str) -> bool {
    last_segment(ty).is_some_and(|segment| segment.ident == name)
}

/// The `T` of `Wrapper<T>`, such as the `ObjectId` of `Option<ObjectId>`.
fn inner<'a>(ty: &'a Type, wrapper: &str) -> Option<&'a Type> {
    let segment = last_segment(ty)?;
    if segment.ident != wrapper {
        return None;
    }
    let PathArguments::AngleBracketed(arguments) = &segment.arguments else {
        return None;
    };
    match arguments.args.first()? {
        GenericArgument::Type(inner) => Some(inner),
        _ => None,
    }
}

/// Whether the type is `T` or `Option<T>`.
fn is_or_option(ty: &Type, name: &str) -> bool {
    is_named(ty, name) || inner(ty, "Option").is_some_and(|inner| is_named(inner, name))
}

fn parse_field(
    field: &syn::Field,
    keys: &mut Vec<Ident>,
) -> syn::Result<(DocField, Vec<Attribute>)> {
    let ident = field.ident.clone().expect("named fields have names");
    let name = ident.to_string().trim_start_matches("r#").to_owned();
    let mut parsed = DocField {
        ident: ident.clone(),
        stored: name.clone(),
        name,
        ty: field.ty.clone(),
        key: false,
        storage: Storage::Value,
        default: false,
        index: None,
    };
    let mut kept = Vec::new();
    for attr in &field.attrs {
        let path = attr.path();
        if path.is_ident("id") {
            parsed.key = true;
            keys.push(ident.clone());
        } else if path.is_ident("field") {
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("rename") {
                    parsed.stored = meta.value()?.parse::<LitStr>()?.value();
                } else if meta.path.is_ident("serde") {
                    parsed.storage = Storage::Serde;
                } else if meta.path.is_ident("skip") {
                    parsed.storage = Storage::Skip;
                } else if meta.path.is_ident("default") {
                    parsed.default = true;
                } else {
                    return Err(
                        meta.error("expected `rename = \"..\"`, `serde`, `skip`, or `default`")
                    );
                }
                Ok(())
            })?;
        } else if path.is_ident("index") || path.is_ident("unique") {
            let mut index = FieldIndex {
                direction: 1,
                unique: path.is_ident("unique"),
                sparse: false,
                expire_after: None,
            };
            if matches!(attr.meta, Meta::List(_)) {
                attr.parse_nested_meta(|meta| {
                    if meta.path.is_ident("desc") {
                        index.direction = -1;
                    } else if meta.path.is_ident("sparse") {
                        index.sparse = true;
                    } else if meta.path.is_ident("unique") {
                        index.unique = true;
                    } else if meta.path.is_ident("expire_after") {
                        index.expire_after = Some(meta.value()?.parse::<LitInt>()?.base10_parse()?);
                    } else {
                        return Err(meta.error(
                            "expected `desc`, `sparse`, `unique`, or `expire_after = <seconds>`",
                        ));
                    }
                    Ok(())
                })?;
            }
            parsed.index = Some(index);
        } else {
            kept.push(attr.clone());
        }
    }
    Ok((parsed, kept))
}

pub(crate) fn expand(args: TokenStream, input: TokenStream) -> syn::Result<TokenStream> {
    let options = parse_options(args)?;
    let mut input: DeriveInput = syn::parse2(input)?;
    if !input.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(
            &input.generics,
            "`#[document]` doesn't support generics",
        ));
    }
    let Data::Struct(DataStruct {
        fields: Fields::Named(named),
        ..
    }) = &mut input.data
    else {
        return Err(syn::Error::new_spanned(
            &input.ident,
            "`#[document]` requires a struct with named fields",
        ));
    };

    let mut keys = Vec::new();
    let mut fields = Vec::new();
    for field in &mut named.named {
        let (parsed, kept) = parse_field(field, &mut keys)?;
        field.attrs = kept;
        fields.push(parsed);
    }

    let name = input.ident.clone();
    let name_text = name.to_string();
    if keys.len() > 1 {
        return Err(syn::Error::new_spanned(
            &keys[1],
            "a document has one `#[id]` field",
        ));
    }
    if keys.is_empty() && !options.embedded {
        match fields.iter_mut().find(|field| field.name == "id") {
            Some(field) => field.key = true,
            None => {
                return Err(syn::Error::new_spanned(
                    &name,
                    "a document needs a key: add an `id` field, mark another field `#[id]`, \
                     or mark the struct `#[document(embedded)]`",
                ));
            }
        }
    }
    for field in &mut fields {
        if field.key {
            field.stored = "_id".to_owned();
            if field.storage != Storage::Value {
                return Err(syn::Error::new_spanned(
                    &field.ident,
                    "the key can't be `serde` or `skip`",
                ));
            }
        }
    }

    let stored = |rust: &str| {
        fields
            .iter()
            .find(|field| field.name == rust && field.storage != Storage::Skip)
            .map(|field| field.stored.clone())
    };
    let created_at = stored("created_at");
    let updated_at = stored("updated_at");
    let deleted_at = stored("deleted_at");
    if options.soft_deletes && deleted_at.is_none() {
        return Err(syn::Error::new_spanned(
            &name,
            "`soft_deletes` needs a `deleted_at: Option<Timestamp>` field",
        ));
    }

    // The struct, with derives and serde attributes for responses...
    if options.serialize {
        let Data::Struct(DataStruct {
            fields: Fields::Named(named),
            ..
        }) = &mut input.data
        else {
            unreachable!()
        };
        for (field, parsed) in named.named.iter_mut().zip(&fields) {
            let ty = &parsed.ty;
            if is_or_option(ty, "PasswordHash") || is_or_option(ty, "RememberToken") {
                field.attrs.push(syn::parse_quote!(#[serde(skip)]));
            } else if is_named(ty, "ObjectId") {
                field.attrs.push(syn::parse_quote!(
                    #[serde(serialize_with = "::laravel_mongodb::__private::serde_helpers::object_id")]
                ));
            } else if inner(ty, "Option").is_some_and(|inner| is_named(inner, "ObjectId")) {
                field.attrs.push(syn::parse_quote!(
                    #[serde(serialize_with = "::laravel_mongodb::__private::serde_helpers::option_object_id")]
                ));
            } else if inner(ty, "Vec").is_some_and(|inner| is_named(inner, "ObjectId")) {
                field.attrs.push(syn::parse_quote!(
                    #[serde(serialize_with = "::laravel_mongodb::__private::serde_helpers::vec_object_id")]
                ));
            }
        }
        input.attrs.insert(
            0,
            syn::parse_quote!(#[derive(::core::clone::Clone, ::core::fmt::Debug, ::laravel_mongodb::__private::serde::Serialize)]),
        );
        input.attrs.insert(
            1,
            syn::parse_quote!(#[serde(crate = "::laravel_mongodb::__private::serde")]),
        );
    } else {
        input.attrs.insert(
            0,
            syn::parse_quote!(#[derive(::core::clone::Clone, ::core::fmt::Debug)]),
        );
    }

    let collection = options
        .collection
        .clone()
        .unwrap_or_else(|| plural(&snake(&name_text)));
    let label = if options.embedded {
        name_text.clone()
    } else {
        collection.clone()
    };

    // Field constants...
    let constants = fields.iter().filter(|field| field.storage != Storage::Skip).map(|field| {
        let ident = &field.ident;
        let ty = &field.ty;
        let stored = &field.stored;
        let doc = format!("The `{}` field, stored as `{stored}`.", field.name);
        quote! {
            #[doc = #doc]
            pub const #ident: ::laravel_mongodb::Field<Self, #ty> = ::laravel_mongodb::Field::new(#stored);
        }
    });

    // Conversions...
    let writes = fields.iter().map(|field| {
        let ident = &field.ident;
        let stored = &field.stored;
        match field.storage {
            Storage::Value => quote! {
                ::laravel_mongodb::__private::__write(&mut __document, #label, #stored, &self.#ident)?;
            },
            Storage::Serde => quote! {
                ::laravel_mongodb::__private::__write_serde(&mut __document, #label, #stored, &self.#ident)?;
            },
            Storage::Skip => quote!(),
        }
    });
    let reads = fields.iter().map(|field| {
        let ident = &field.ident;
        let ty = &field.ty;
        let stored = &field.stored;
        match (field.storage, field.default) {
            (Storage::Skip, _) => quote!(#ident: ::core::default::Default::default()),
            (Storage::Value, false) => quote! {
                #ident: ::laravel_mongodb::__private::__read::<#ty>(&mut __document, #label, #stored)?
            },
            (Storage::Value, true) => quote! {
                #ident: ::laravel_mongodb::__private::__read_or_default::<#ty>(&mut __document, #label, #stored)?
            },
            (Storage::Serde, false) => quote! {
                #ident: ::laravel_mongodb::__private::__read_serde::<#ty>(&mut __document, #label, #stored, ::core::option::Option::None)?
            },
            (Storage::Serde, true) => quote! {
                #ident: ::laravel_mongodb::__private::__read_serde::<#ty>(
                    &mut __document, #label, #stored,
                    ::core::option::Option::Some(<#ty as ::core::default::Default>::default),
                )?
            },
        }
    });
    let stored_names = fields
        .iter()
        .filter(|field| field.storage != Storage::Skip)
        .map(|field| {
            let rust = &field.name;
            let stored = &field.stored;
            quote!(#rust => ::core::option::Option::Some(#stored))
        });

    let vis = &input.vis;
    let conversions = quote! {
        #[doc(hidden)]
        pub fn __to_document(&self) -> ::laravel_mongodb::Result<::laravel_mongodb::bson::Document> {
            let mut __document = ::laravel_mongodb::bson::Document::new();
            #(#writes)*
            ::core::result::Result::Ok(__document)
        }

        #[doc(hidden)]
        pub fn __from_document(
            mut __document: ::laravel_mongodb::bson::Document,
        ) -> ::laravel_mongodb::Result<Self> {
            ::core::result::Result::Ok(Self { #(#reads,)* })
        }

        #[doc(hidden)]
        pub fn __stored_name(field: &str) -> ::core::option::Option<&'static str> {
            match field {
                #(#stored_names,)*
                _ => ::core::option::Option::None,
            }
        }
    };

    if options.embedded {
        return Ok(quote! {
            #input

            #[allow(non_upper_case_globals, dead_code)]
            impl #name {
                #(#constants)*
                #conversions
            }

            impl ::laravel_mongodb::MongoValue for #name {
                fn to_bson(&self) -> ::laravel_mongodb::Result<::laravel_mongodb::bson::Bson> {
                    self.__to_document().map(::laravel_mongodb::bson::Bson::Document)
                }

                fn from_bson(value: ::laravel_mongodb::bson::Bson) -> ::laravel_mongodb::Result<Self> {
                    Self::__from_document(::laravel_mongodb::__private::__embedded(value, #name_text)?)
                }
            }
        });
    }

    let key = fields
        .iter()
        .find(|field| field.key)
        .expect("the key was found above");
    let key_ident = &key.ident;
    let key_ty = &key.ty;

    let option = |value: &Option<String>| match value {
        Some(value) => quote!(::core::option::Option::Some(#value)),
        None => quote!(::core::option::Option::None),
    };
    let connection = option(&options.connection);
    let created_at_tokens = option(&created_at);
    let updated_at_tokens = option(&updated_at);
    let deleted_at_tokens = option(&if options.soft_deletes {
        deleted_at
    } else {
        None
    });
    let password = option(
        &fields
            .iter()
            .find(|field| is_or_option(&field.ty, "PasswordHash"))
            .map(|field| field.stored.clone()),
    );
    let remember = option(
        &fields
            .iter()
            .find(|field| is_or_option(&field.ty, "RememberToken"))
            .map(|field| field.stored.clone()),
    );

    // Indexes...
    let spec = |keys: Vec<(String, i32)>, unique: bool, sparse: bool, expire: Option<u64>| {
        let keys = keys
            .iter()
            .map(|(field, direction)| quote!((#field, #direction)));
        let expire = match expire {
            Some(seconds) => quote!(::core::option::Option::Some(#seconds)),
            None => quote!(::core::option::Option::None),
        };
        quote! {
            ::laravel_mongodb::__private::IndexSpec {
                keys: &[#(#keys),*],
                unique: #unique,
                sparse: #sparse,
                expire_after_seconds: #expire,
            }
        }
    };
    let mut indexes = Vec::new();
    for field in &fields {
        if let Some(index) = &field.index {
            indexes.push(spec(
                vec![(field.stored.clone(), index.direction)],
                index.unique,
                index.sparse,
                index.expire_after,
            ));
        }
    }
    for index in &options.indexes {
        let keys = index
            .keys
            .iter()
            .map(|key| {
                let text = key.value();
                let (name, direction) = match text.strip_prefix('-') {
                    Some(name) => (name.to_owned(), -1),
                    None => (text.clone(), 1),
                };
                let name = stored(&name).unwrap_or(name);
                (name, direction)
            })
            .collect();
        indexes.push(spec(keys, index.unique, false, None));
    }

    let parameter = options
        .route_parameter
        .clone()
        .unwrap_or_else(|| snake(&name_text));

    // Builders...
    let create = format_ident!("{}Create", name);
    let update = format_ident!("{}Update", name);
    let setters: Vec<_> = fields
        .iter()
        .filter(|field| field.storage != Storage::Skip)
        .map(|field| {
            let ident = &field.ident;
            let ty = &field.ty;
            let doc = format!("Set `{}`.", field.name);
            if field.storage == Storage::Serde {
                return quote! {
                    #[doc = #doc]
                    #[must_use]
                    pub fn #ident(self, value: #ty) -> Self {
                        Self(self.0.set_serde(#name::#ident, &value))
                    }
                };
            }
            quote! {
                #[doc = #doc]
                #[must_use]
                pub fn #ident(self, value: impl ::laravel_mongodb::FillValue<#ty>) -> Self {
                    Self(self.0.set(#name::#ident, value))
                }
            }
        })
        .collect();
    let update_setters = setters
        .iter()
        .zip(fields.iter().filter(|field| field.storage != Storage::Skip))
        .filter_map(|(setter, field)| (!field.key).then_some(setter));
    let create_doc = format!("A new `{name_text}` being built. Await it to insert the document.");
    let update_doc = format!("Changes to a `{name_text}`. Await them to apply them atomically.");

    let registration_name = &name_text;
    let partial = options.partial;
    // A partial document declares only some of the stored fields, so nothing that writes the
    // whole document is generated for it: storing it would drop the fields it doesn't declare.
    let whole_writes = if options.partial {
        quote! {}
    } else {
        quote! {
            /// Start building a new document.
            pub fn create() -> #create {
                #create(::laravel_mongodb::__private::ops::create())
            }

            /// Create a document from a struct that fills it, such as a validated form.
            pub async fn create_from(fill: impl ::laravel_mongodb::Fill<Self>) -> ::laravel_mongodb::Result<Self> {
                ::laravel_mongodb::__private::ops::create_from(fill).await
            }

            /// Insert complete documents as they are, and return how many were inserted.
            pub async fn insert_many(
                documents: impl ::core::iter::IntoIterator<Item = Self>,
            ) -> ::laravel_mongodb::Result<u64> {
                ::laravel_mongodb::__private::ops::insert_many(documents).await
            }

            /// Store every field as it is now, inserting the document if it isn't stored yet.
            pub async fn save(&mut self) -> ::laravel_mongodb::Result<()> {
                ::laravel_mongodb::__private::ops::save(self).await
            }
        }
    };

    Ok(quote! {
        #input

        #[allow(non_upper_case_globals, dead_code)]
        impl #name {
            #(#constants)*
            #conversions

            /// A query for documents of this type.
            #[must_use]
            pub fn query() -> ::laravel_mongodb::Query<Self> {
                ::laravel_mongodb::__private::ops::query()
            }

            /// Every document of this type.
            pub async fn all() -> ::laravel_mongodb::Result<::std::vec::Vec<Self>> {
                ::laravel_mongodb::__private::ops::all().await
            }

            /// The document with this key.
            pub async fn find(
                key: impl ::laravel_mongodb::IntoValue<#key_ty>,
            ) -> ::laravel_mongodb::Result<::core::option::Option<Self>> {
                ::laravel_mongodb::__private::ops::find(key).await
            }

            /// The document with this key, or a `404` error.
            pub async fn find_or_fail(key: impl ::laravel_mongodb::IntoValue<#key_ty>) -> ::laravel_mongodb::Result<Self> {
                ::laravel_mongodb::__private::ops::find_or_fail(key).await
            }

            /// The documents with these keys.
            pub async fn find_many<V: ::laravel_mongodb::IntoValue<#key_ty>>(
                keys: impl ::core::iter::IntoIterator<Item = V>,
            ) -> ::laravel_mongodb::Result<::std::vec::Vec<Self>> {
                ::laravel_mongodb::__private::ops::find_many(keys).await
            }

            /// The first document that matches `filter`.
            pub async fn first_where(
                filter: ::laravel_mongodb::Filter,
            ) -> ::laravel_mongodb::Result<::core::option::Option<Self>> {
                ::laravel_mongodb::__private::ops::first_where(filter).await
            }

            /// How many documents there are.
            pub async fn count() -> ::laravel_mongodb::Result<u64> {
                ::laravel_mongodb::__private::ops::count::<Self>().await
            }

            #whole_writes

            /// Delete the documents with these keys, and return how many were deleted.
            pub async fn destroy<V: ::laravel_mongodb::IntoValue<#key_ty>>(
                keys: impl ::core::iter::IntoIterator<Item = V>,
            ) -> ::laravel_mongodb::Result<u64> {
                ::laravel_mongodb::__private::ops::destroy::<Self, V>(keys).await
            }

            /// Delete every document of this type.
            pub async fn truncate() -> ::laravel_mongodb::Result<()> {
                ::laravel_mongodb::__private::ops::truncate::<Self>().await
            }

            /// Run an aggregation pipeline on the collection.
            pub async fn aggregate(
                pipeline: impl ::core::iter::IntoIterator<Item = ::laravel_mongodb::bson::Document>,
            ) -> ::laravel_mongodb::Result<::std::vec::Vec<::laravel_mongodb::bson::Document>> {
                ::laravel_mongodb::__private::ops::aggregate::<Self>(pipeline).await
            }

            /// The driver's collection, for anything the query builder doesn't cover.
            pub async fn collection() -> ::laravel_mongodb::Result<
                ::laravel_mongodb::mongodb::Collection<::laravel_mongodb::bson::Document>,
            > {
                ::laravel_mongodb::document::collection::<Self>().await
            }

            /// Change this document's fields.
            pub fn update(&mut self) -> #update<'_> {
                #update(::laravel_mongodb::__private::ops::update(self))
            }


            /// Delete the document, or mark it deleted when it has soft deletes. Returns whether
            /// it was stored.
            pub async fn delete(&mut self) -> ::laravel_mongodb::Result<bool> {
                ::laravel_mongodb::__private::ops::delete(self).await
            }

            /// Delete the document for good, even with soft deletes.
            pub async fn force_delete(&self) -> ::laravel_mongodb::Result<bool> {
                ::laravel_mongodb::__private::ops::force_delete(self).await
            }

            /// Restore a soft deleted document.
            pub async fn restore(&mut self) -> ::laravel_mongodb::Result<bool> {
                ::laravel_mongodb::__private::ops::restore(self).await
            }

            /// Whether the document is soft deleted.
            #[must_use]
            pub fn trashed(&self) -> bool {
                ::laravel_mongodb::__private::ops::trashed(self).unwrap_or(false)
            }

            /// The document as it's stored now.
            pub async fn fresh(&self) -> ::laravel_mongodb::Result<::core::option::Option<Self>> {
                ::laravel_mongodb::__private::ops::fresh(self).await
            }

            /// Reload the document's fields from the database.
            pub async fn refresh(&mut self) -> ::laravel_mongodb::Result<()> {
                ::laravel_mongodb::__private::ops::refresh(self).await
            }
        }

        impl ::laravel_mongodb::Document for #name {
            type Key = #key_ty;

            const COLLECTION: &'static str = #collection;
            const CONNECTION: ::core::option::Option<&'static str> = #connection;
            const CREATED_AT: ::core::option::Option<&'static str> = #created_at_tokens;
            const UPDATED_AT: ::core::option::Option<&'static str> = #updated_at_tokens;
            const DELETED_AT: ::core::option::Option<&'static str> = #deleted_at_tokens;
            const INDEXES: &'static [::laravel_mongodb::__private::IndexSpec] = &[#(#indexes),*];
            const PASSWORD_FIELD: ::core::option::Option<&'static str> = #password;
            const REMEMBER_TOKEN_FIELD: ::core::option::Option<&'static str> = #remember;
            const PARTIAL: bool = #partial;

            fn key(&self) -> &#key_ty {
                &self.#key_ident
            }

            fn to_document(&self) -> ::laravel_mongodb::Result<::laravel_mongodb::bson::Document> {
                self.__to_document()
            }

            fn from_document(document: ::laravel_mongodb::bson::Document) -> ::laravel_mongodb::Result<Self> {
                Self::__from_document(document)
            }

            fn stored_name(field: &str) -> ::core::option::Option<&'static str> {
                Self::__stored_name(field)
            }
        }

        ::laravel_mongodb::__private::inventory::submit! {
            ::laravel_mongodb::__private::Registration {
                type_name: #registration_name,
                collection: #collection,
                connection: #connection,
                indexes: <#name as ::laravel_mongodb::Document>::INDEXES,
            }
        }

        impl ::laravel_mongodb::__private::laravel::routing::RouteModel for #name {
            const PARAMETER: &'static str = #parameter;
            type Key = #key_ty;

            fn find(
                key: #key_ty,
            ) -> impl ::core::future::Future<Output = ::laravel_mongodb::Result<::core::option::Option<Self>>> + ::core::marker::Send {
                ::laravel_mongodb::__private::ops::find::<Self>(key)
            }

            fn __find_in_route<'__a>(
                param: &'__a ::laravel_mongodb::__private::laravel::routing::__Parameter,
                _parents: &'__a [::laravel_mongodb::__private::laravel::routing::__Parameter],
            ) -> impl ::core::future::Future<Output = ::laravel_mongodb::Result<::core::option::Option<Self>>> + ::core::marker::Send + '__a {
                ::laravel_mongodb::__private::find_in_route::<Self>(param)
            }
        }

        impl<__S: ::core::marker::Send + ::core::marker::Sync>
            ::laravel_mongodb::__private::laravel::axum::extract::FromRequestParts<__S> for #name
        {
            type Rejection = ::laravel_mongodb::__private::laravel::Error;

            async fn from_request_parts(
                parts: &mut ::laravel_mongodb::__private::laravel::axum::http::request::Parts,
                state: &__S,
            ) -> ::core::result::Result<Self, Self::Rejection> {
                <::laravel_mongodb::__private::laravel::routing::Bound<Self> as ::laravel_mongodb::__private::laravel::axum::extract::FromRequestParts<__S>>::from_request_parts(parts, state)
                    .await
                    .map(|bound| bound.0)
            }
        }

        #[doc = #create_doc]
        #[must_use = "a create does nothing until it's awaited"]
        #vis struct #create(::laravel_mongodb::Create<#name>);

        #[allow(dead_code)]
        impl #create {
            #(#setters)*

            /// Set `field` to `value`.
            pub fn set<__T>(self, field: ::laravel_mongodb::Field<#name, __T>, value: impl ::laravel_mongodb::FillValue<__T>) -> Self {
                Self(self.0.set(field, value))
            }

            /// Set the fields that `fill`, such as a validated form, fills.
            pub fn fill(self, fill: impl ::laravel_mongodb::Fill<#name>) -> Self {
                Self(self.0.fill(fill))
            }

            /// The document the create would insert, without inserting it.
            pub async fn make(self) -> ::laravel_mongodb::Result<#name> {
                self.0.make().await
            }
        }

        impl ::core::future::IntoFuture for #create {
            type Output = ::laravel_mongodb::Result<#name>;
            type IntoFuture = <::laravel_mongodb::Create<#name> as ::core::future::IntoFuture>::IntoFuture;

            fn into_future(self) -> Self::IntoFuture {
                ::core::future::IntoFuture::into_future(self.0)
            }
        }

        #[doc = #update_doc]
        #[must_use = "an update does nothing until it's awaited"]
        #vis struct #update<'__a>(::laravel_mongodb::Update<'__a, #name>);

        #[allow(dead_code)]
        impl #update<'_> {
            #(#update_setters)*

            /// Set `field` to `value`.
            pub fn set<__T>(self, field: ::laravel_mongodb::Field<#name, __T>, value: impl ::laravel_mongodb::FillValue<__T>) -> Self {
                Self(self.0.set(field, value))
            }

            /// Set the fields that `fill`, such as a validated form, fills.
            pub fn fill(self, fill: impl ::laravel_mongodb::Fill<#name>) -> Self {
                Self(self.0.fill(fill))
            }

            /// Add `amount` to a numeric field, atomically.
            pub fn increment<__T>(self, field: ::laravel_mongodb::Field<#name, __T>, amount: impl ::laravel_mongodb::IntoValue<__T>) -> Self {
                Self(self.0.increment(field, amount))
            }

            /// Subtract `amount` from a numeric field, atomically.
            pub fn decrement<__T>(self, field: ::laravel_mongodb::Field<#name, __T>, amount: impl ::laravel_mongodb::IntoValue<__T>) -> Self {
                Self(self.0.decrement(field, amount))
            }

            /// Remove a field from the stored document.
            pub fn unset<__T>(self, field: ::laravel_mongodb::Field<#name, __T>) -> Self {
                Self(self.0.unset(field))
            }

            /// Append `value` to a list field.
            pub fn push<__E>(self, field: ::laravel_mongodb::Field<#name, ::std::vec::Vec<__E>>, value: impl ::laravel_mongodb::IntoValue<__E>) -> Self {
                Self(self.0.push(field, value))
            }

            /// Append `value` to a list field unless the list already has it.
            pub fn add_to_set<__E>(self, field: ::laravel_mongodb::Field<#name, ::std::vec::Vec<__E>>, value: impl ::laravel_mongodb::IntoValue<__E>) -> Self {
                Self(self.0.add_to_set(field, value))
            }

            /// Remove every occurrence of `value` from a list field.
            pub fn pull<__E>(self, field: ::laravel_mongodb::Field<#name, ::std::vec::Vec<__E>>, value: impl ::laravel_mongodb::IntoValue<__E>) -> Self {
                Self(self.0.pull(field, value))
            }
        }

        impl<'__a> ::core::future::IntoFuture for #update<'__a> {
            type Output = ::laravel_mongodb::Result<()>;
            type IntoFuture = <::laravel_mongodb::Update<'__a, #name> as ::core::future::IntoFuture>::IntoFuture;

            fn into_future(self) -> Self::IntoFuture {
                ::core::future::IntoFuture::into_future(self.0)
            }
        }
    })
}
