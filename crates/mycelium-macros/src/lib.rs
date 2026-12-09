//! Proc-macros for `#[derive(Component, Event, Tune, SchemaValue)]` enforcing
//! `#[repr(C)]` value-only layout and generating `SchemaDescriptor` metadata (`ECS-3`, `ECS-4`).

use proc_macro::TokenStream;
use proc_macro2::TokenStream as TokenStream2;
use quote::{format_ident, quote};
use syn::{
    Attribute, Data, DeriveInput, Expr, ExprLit, Fields, Lit, Meta, Result, Type,
    parse_macro_input, spanned::Spanned,
};

#[proc_macro_derive(Component, attributes(component, tune))]
pub fn derive_component(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    match expand_component_like(&input, DeriveRole::Component) {
        Ok(ts) => ts.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

#[proc_macro_derive(Event, attributes(event))]
pub fn derive_event(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    match expand_component_like(&input, DeriveRole::Event) {
        Ok(ts) => ts.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

#[proc_macro_derive(Tune, attributes(tune_resource, tune))]
pub fn derive_tune(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    match expand_component_like(&input, DeriveRole::Tune) {
        Ok(ts) => ts.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

#[proc_macro_derive(ClientIntent, attributes(client_intent))]
pub fn derive_client_intent(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    match expand_component_like(&input, DeriveRole::ClientIntent) {
        Ok(ts) => ts.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

#[proc_macro_derive(SchemaValue, attributes(schema_value, tune))]
pub fn derive_schema_value(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    match expand_schema_value(&input) {
        Ok(ts) => ts.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DeriveRole {
    Component,
    Event,
    Tune,
    ClientIntent,
}

struct ContainerAttrs {
    slug: String,
    replicated: bool,
    predicted: bool,
    spatial: bool,
    tuneable: bool,
    pod: bool,
}

fn has_repr_c(attrs: &[Attribute]) -> bool {
    for attr in attrs {
        if attr.path().is_ident("repr") {
            let mut found = false;
            let _ = attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("C") || meta.path.is_ident("transparent") {
                    found = true;
                }
                Ok(())
            });
            if found {
                return true;
            }
        }
    }
    false
}

fn to_snake_case(ident: &str) -> String {
    let mut out = String::with_capacity(ident.len() + 4);
    for (i, ch) in ident.chars().enumerate() {
        if ch.is_ascii_uppercase() {
            if i > 0 {
                out.push('_');
            }
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

fn parse_container_attrs(
    input: &DeriveInput,
    attr_name: &str,
    default_tune: bool,
) -> Result<ContainerAttrs> {
    let mut out = ContainerAttrs {
        slug: to_snake_case(&input.ident.to_string()),
        replicated: false,
        predicted: false,
        spatial: false,
        tuneable: default_tune,
        pod: false,
    };

    for attr in &input.attrs {
        if attr.path().is_ident(attr_name) {
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("slug") {
                    let value = meta.value()?;
                    let lit: Lit = value.parse()?;
                    if let Lit::Str(s) = lit {
                        out.slug = s.value();
                    } else {
                        return Err(meta.error("expected string literal for `slug`"));
                    }
                } else if meta.path.is_ident("replicated") {
                    out.replicated = true;
                } else if meta.path.is_ident("predicted") {
                    out.predicted = true;
                    out.replicated = true;
                } else if meta.path.is_ident("spatial") {
                    out.spatial = true;
                } else if meta.path.is_ident("tuneable") {
                    out.tuneable = true;
                } else if meta.path.is_ident("pod") {
                    out.pod = true;
                } else {
                    return Err(meta.error("unknown attribute option"));
                }
                Ok(())
            })?;
        }
    }
    Ok(out)
}

fn reject_forbidden_heap_type(ty: &Type) -> Result<()> {
    match ty {
        Type::Reference(r) => {
            return Err(syn::Error::new(
                r.span(),
                "ECS components/events cannot contain references (`ECS-3`)",
            ));
        }
        Type::Ptr(p) => {
            return Err(syn::Error::new(
                p.span(),
                "ECS components/events cannot contain raw pointers (`ECS-3`)",
            ));
        }
        Type::Path(tp) => {
            if let Some(seg) = tp.path.segments.last() {
                let name = seg.ident.to_string();
                if matches!(
                    name.as_str(),
                    "String" | "Vec" | "Box" | "Arc" | "Rc" | "HashMap" | "BTreeMap"
                ) {
                    return Err(syn::Error::new(
                        seg.ident.span(),
                        format!(
                            "`{name}` is heap-allocated and forbidden in ECS components (`D-6`, `ECS-3`); use `SymbolId`, `BlobId`, or fixed `[T; N]` arrays"
                        ),
                    ));
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn parse_tune_attr(attrs: &[Attribute]) -> Result<Option<TokenStream2>> {
    for attr in attrs {
        if attr.path().is_ident("tune") {
            let mut min = 0.0_f64;
            let mut max = 100.0_f64;
            let mut step = 0.1_f64;
            let mut unit = String::new();
            if matches!(attr.meta, Meta::List(_)) {
                attr.parse_nested_meta(|meta| {
                    let value = meta.value()?;
                    let expr: Expr = value.parse()?;
                    if meta.path.is_ident("min") {
                        min = parse_f64_expr(&expr)?;
                    } else if meta.path.is_ident("max") {
                        max = parse_f64_expr(&expr)?;
                    } else if meta.path.is_ident("step") {
                        step = parse_f64_expr(&expr)?;
                    } else if meta.path.is_ident("unit") {
                        if let Expr::Lit(ExprLit {
                            lit: Lit::Str(s), ..
                        }) = expr
                        {
                            unit = s.value();
                        } else {
                            return Err(meta.error("expected string literal for `unit`"));
                        }
                    } else {
                        return Err(meta.error("unknown #[tune(...)] key"));
                    }
                    Ok(())
                })?;
            }
            return Ok(Some(quote! {
                ::core::option::Option::Some(::mycelium_api::schema::TuneRange {
                    min: #min,
                    max: #max,
                    step: #step,
                    unit: #unit,
                })
            }));
        }
    }
    Ok(None)
}

fn parse_f64_expr(expr: &Expr) -> Result<f64> {
    match expr {
        Expr::Lit(ExprLit {
            lit: Lit::Float(f), ..
        }) => f.base10_parse(),
        Expr::Lit(ExprLit {
            lit: Lit::Int(i), ..
        }) => i.base10_parse::<i64>().map(|v| v as f64),
        Expr::Unary(u) if matches!(u.op, syn::UnOp::Neg(_)) => Ok(-parse_f64_expr(&u.expr)?),
        _ => Err(syn::Error::new(expr.span(), "expected numeric literal")),
    }
}

fn expand_component_like(input: &DeriveInput, role: DeriveRole) -> Result<TokenStream2> {
    if !has_repr_c(&input.attrs) {
        return Err(syn::Error::new(
            input.ident.span(),
            "#[derive(Component/Event/Tune)] requires `#[repr(C)]` or `#[repr(transparent)]` (`ECS-3`)",
        ));
    }
    if !input.generics.params.is_empty() {
        return Err(syn::Error::new(
            input.generics.span(),
            "ECS schema types cannot have generic parameters",
        ));
    }

    let attr_name = match role {
        DeriveRole::Component => "component",
        DeriveRole::Event => "event",
        DeriveRole::Tune => "tune_resource",
        DeriveRole::ClientIntent => "client_intent",
    };
    let mut cattrs = parse_container_attrs(input, attr_name, role == DeriveRole::Tune)?;

    let Data::Struct(data) = &input.data else {
        return Err(syn::Error::new(
            input.ident.span(),
            "Component/Event/Tune/ClientIntent must be a `#[repr(C)]` struct with named fields",
        ));
    };

    let mut field_descriptors = Vec::new();
    let mut read_fields = Vec::new();
    let mut write_fields = Vec::new();

    let name = &input.ident;
    let role_tag = match role {
        DeriveRole::Component => "COMP",
        DeriveRole::Event => "EVENT",
        DeriveRole::Tune => "TUNE",
        DeriveRole::ClientIntent => "INTENT",
    };

    match &data.fields {
        Fields::Named(named) => {
            for f in &named.named {
                reject_forbidden_heap_type(&f.ty)?;
                let f_ident = f.ident.as_ref().expect("named field");
                let f_name = f_ident.to_string();
                let f_ty = &f.ty;
                let tune_ts = match parse_tune_attr(&f.attrs)? {
                    Some(ts) => {
                        cattrs.tuneable = true;
                        ts
                    }
                    None => quote! { ::core::option::Option::None },
                };

                field_descriptors.push(quote! {
                    ::mycelium_api::schema::FieldDescriptor {
                        name: #f_name,
                        kind: <#f_ty as ::mycelium_api::SchemaValueType>::FIELD_KIND,
                        offset: ::core::mem::offset_of!(#name, #f_ident),
                        size: ::core::mem::size_of::<#f_ty>(),
                        tune: #tune_ts,
                    }
                });
                read_fields.push(quote! {
                    #f_ident: {
                        let off = ::core::mem::offset_of!(#name, #f_ident);
                        let sz = ::core::mem::size_of::<#f_ty>();
                        <#f_ty as ::mycelium_api::SchemaValueType>::read_le(&bytes[off..off + sz])
                    }
                });
                write_fields.push(quote! {
                    {
                        let off = ::core::mem::offset_of!(#name, #f_ident);
                        let sz = ::core::mem::size_of::<#f_ty>();
                        ::mycelium_api::SchemaValueType::write_le(&self.#f_ident, &mut bytes[off..off + sz]);
                    }
                });
            }
        }
        Fields::Unit => {}
        Fields::Unnamed(_) => {
            return Err(syn::Error::new(
                input.ident.span(),
                "tuple structs are not supported; use named fields for self-describing schemas",
            ));
        }
    }

    let slug = &cattrs.slug;
    let is_pod = cattrs.pod;
    let mut flags_bits: u16 = 0;
    if cattrs.replicated {
        flags_bits |= 1 << 0;
    }
    if cattrs.predicted {
        flags_bits |= 1 << 1;
    }
    if cattrs.spatial {
        flags_bits |= 1 << 2;
    }
    if cattrs.tuneable {
        flags_bits |= 1 << 3;
    }

    let fields_static = format_ident!(
        "__MYCELIUM_{}_FIELDS_{}",
        role_tag,
        name.to_string().to_uppercase()
    );
    let id_static = format_ident!("__MYCELIUM_COMP_ID_{}", name.to_string().to_uppercase());
    let write_default_fn = format_ident!(
        "__mycelium_{}_default_{}",
        role_tag.to_ascii_lowercase(),
        to_snake_case(&name.to_string())
    );

    let pod_assertion = if is_pod {
        quote! {
            const _: fn() = || {
                fn assert_pod<T: ::mycelium_api::bytemuck::Pod>() {}
                assert_pod::<#name>();
            };
        }
    } else {
        quote! {}
    };

    let construct_self = if read_fields.is_empty() {
        quote! { Self }
    } else {
        quote! { Self { #(#read_fields),* } }
    };

    let role_impl = match role {
        DeriveRole::Component => quote! {
            static #id_static: ::core::sync::atomic::AtomicU16 =
                ::core::sync::atomic::AtomicU16::new(u16::MAX);

            impl ::mycelium_api::Component for #name {
                const SCHEMA: ::mycelium_api::schema::SchemaDescriptor =
                    ::mycelium_api::schema::SchemaDescriptor::new(
                        #slug,
                        ::core::mem::size_of::<Self>(),
                        ::core::mem::align_of::<Self>(),
                        ::mycelium_api::schema::ComponentFlags(#flags_bits),
                        #fields_static,
                        #write_default_fn,
                        #is_pod,
                    );

                #[inline]
                fn cached_id() -> ::mycelium_api::schema::ComponentId {
                    ::mycelium_api::schema::ComponentId(
                        #id_static.load(::core::sync::atomic::Ordering::Relaxed),
                    )
                }

                #[inline]
                fn bind_id(id: ::mycelium_api::schema::ComponentId) {
                    #id_static.store(id.0, ::core::sync::atomic::Ordering::Relaxed);
                }

                #[inline]
                fn read_component_bytes(bytes: &[u8]) -> Self {
                    debug_assert_eq!(bytes.len(), ::core::mem::size_of::<Self>());
                    #construct_self
                }

                #[inline]
                fn write_component_bytes(&self, bytes: &mut [u8]) {
                    debug_assert_eq!(bytes.len(), ::core::mem::size_of::<Self>());
                    bytes.fill(0);
                    #(#write_fields)*
                }
            }
        },
        DeriveRole::Event => quote! {
            impl ::mycelium_api::Event for #name {
                const SCHEMA: ::mycelium_api::schema::SchemaDescriptor =
                    ::mycelium_api::schema::SchemaDescriptor::new(
                        #slug,
                        ::core::mem::size_of::<Self>(),
                        ::core::mem::align_of::<Self>(),
                        ::mycelium_api::schema::ComponentFlags(#flags_bits),
                        #fields_static,
                        #write_default_fn,
                        #is_pod,
                    );

                #[inline]
                fn read_event_bytes(bytes: &[u8]) -> Self {
                    debug_assert_eq!(bytes.len(), ::core::mem::size_of::<Self>());
                    #construct_self
                }

                #[inline]
                fn write_event_bytes(&self, bytes: &mut [u8]) {
                    debug_assert_eq!(bytes.len(), ::core::mem::size_of::<Self>());
                    bytes.fill(0);
                    #(#write_fields)*
                }
            }
        },
        DeriveRole::Tune => quote! {
            impl ::mycelium_api::Tune for #name {
                const SCHEMA: ::mycelium_api::schema::SchemaDescriptor =
                    ::mycelium_api::schema::SchemaDescriptor::new(
                        #slug,
                        ::core::mem::size_of::<Self>(),
                        ::core::mem::align_of::<Self>(),
                        ::mycelium_api::schema::ComponentFlags(#flags_bits),
                        #fields_static,
                        #write_default_fn,
                        #is_pod,
                    );

                #[inline]
                fn read_tune_bytes(bytes: &[u8]) -> Self {
                    debug_assert_eq!(bytes.len(), ::core::mem::size_of::<Self>());
                    #construct_self
                }

                #[inline]
                fn write_tune_bytes(&self, bytes: &mut [u8]) {
                    debug_assert_eq!(bytes.len(), ::core::mem::size_of::<Self>());
                    bytes.fill(0);
                    #(#write_fields)*
                }
            }
        },
        DeriveRole::ClientIntent => quote! {
            impl ::mycelium_api::ClientIntent for #name {
                const SCHEMA: ::mycelium_api::schema::SchemaDescriptor =
                    ::mycelium_api::schema::SchemaDescriptor::new(
                        #slug,
                        ::core::mem::size_of::<Self>(),
                        ::core::mem::align_of::<Self>(),
                        ::mycelium_api::schema::ComponentFlags(#flags_bits),
                        #fields_static,
                        #write_default_fn,
                        #is_pod,
                    );

                #[inline]
                fn read_intent_bytes(bytes: &[u8]) -> Self {
                    debug_assert_eq!(bytes.len(), ::core::mem::size_of::<Self>());
                    #construct_self
                }

                #[inline]
                fn write_intent_bytes(&self, bytes: &mut [u8]) {
                    debug_assert_eq!(bytes.len(), ::core::mem::size_of::<Self>());
                    bytes.fill(0);
                    #(#write_fields)*
                }
            }
        },
    };

    let write_default_call = match role {
        DeriveRole::Component => {
            quote! { ::mycelium_api::Component::write_component_bytes(&val, buf); }
        }
        DeriveRole::Event => quote! { ::mycelium_api::Event::write_event_bytes(&val, buf); },
        DeriveRole::Tune => quote! { ::mycelium_api::Tune::write_tune_bytes(&val, buf); },
        DeriveRole::ClientIntent => {
            quote! { ::mycelium_api::ClientIntent::write_intent_bytes(&val, buf); }
        }
    };

    Ok(quote! {
        const _: fn() = || {
            fn assert_value_bounds<T: ::core::marker::Copy + ::core::marker::Send + ::core::marker::Sync + ::core::default::Default + 'static>() {}
            assert_value_bounds::<#name>();
        };
        #pod_assertion

        static #fields_static: &[::mycelium_api::schema::FieldDescriptor] = &[
            #(#field_descriptors),*
        ];

        #[allow(non_snake_case)]
        fn #write_default_fn(buf: &mut [u8]) {
            let val = <#name as ::core::default::Default>::default();
            #write_default_call
        }

        #role_impl
    })
}

fn expand_schema_value(input: &DeriveInput) -> Result<TokenStream2> {
    if !has_repr_c(&input.attrs) {
        return Err(syn::Error::new(
            input.ident.span(),
            "#[derive(SchemaValue)] requires `#[repr(C)]`",
        ));
    }
    let name = &input.ident;
    let slug = to_snake_case(&name.to_string());

    let Data::Struct(data) = &input.data else {
        return Err(syn::Error::new(
            input.ident.span(),
            "#[derive(SchemaValue)] currently supports named `#[repr(C)]` structs",
        ));
    };
    let Fields::Named(named) = &data.fields else {
        return Err(syn::Error::new(
            input.ident.span(),
            "#[derive(SchemaValue)] requires named fields",
        ));
    };

    let mut field_descriptors = Vec::new();
    let mut read_fields = Vec::new();
    let mut write_fields = Vec::new();
    for f in &named.named {
        reject_forbidden_heap_type(&f.ty)?;
        let f_ident = f.ident.as_ref().expect("named field");
        let f_name = f_ident.to_string();
        let f_ty = &f.ty;
        let tune_ts = match parse_tune_attr(&f.attrs)? {
            Some(ts) => ts,
            None => quote! { ::core::option::Option::None },
        };
        field_descriptors.push(quote! {
            ::mycelium_api::schema::FieldDescriptor {
                name: #f_name,
                kind: <#f_ty as ::mycelium_api::SchemaValueType>::FIELD_KIND,
                offset: ::core::mem::offset_of!(#name, #f_ident),
                size: ::core::mem::size_of::<#f_ty>(),
                tune: #tune_ts,
            }
        });
        read_fields.push(quote! {
            #f_ident: {
                let off = ::core::mem::offset_of!(#name, #f_ident);
                let sz = ::core::mem::size_of::<#f_ty>();
                <#f_ty as ::mycelium_api::SchemaValueType>::read_le(&bytes[off..off + sz])
            }
        });
        write_fields.push(quote! {
            {
                let off = ::core::mem::offset_of!(#name, #f_ident);
                let sz = ::core::mem::size_of::<#f_ty>();
                ::mycelium_api::SchemaValueType::write_le(&self.#f_ident, &mut bytes[off..off + sz]);
            }
        });
    }

    let fields_static = format_ident!("__MYCELIUM_VAL_FIELDS_{}", name.to_string().to_uppercase());

    Ok(quote! {
        static #fields_static: &[::mycelium_api::schema::FieldDescriptor] = &[
            #(#field_descriptors),*
        ];

        impl ::mycelium_api::SchemaValueType for #name {
            const FIELD_KIND: ::mycelium_api::schema::FieldKind =
                ::mycelium_api::schema::FieldKind::Record {
                    slug: #slug,
                    size: ::core::mem::size_of::<Self>(),
                    fields: #fields_static,
                };

            #[inline]
            fn read_le(bytes: &[u8]) -> Self {
                Self { #(#read_fields),* }
            }

            #[inline]
            fn write_le(&self, bytes: &mut [u8]) {
                bytes.fill(0);
                #(#write_fields)*
            }
        }
    })
}
