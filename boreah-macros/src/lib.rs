// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Attribute macro for the Boreah runtime.
#![forbid(unsafe_code)]

mod access;
mod cursor;
mod layout;
mod parse;

use parse::{Access, Config, Field, Handling};
use proc_macro2::{Ident, TokenStream};
use quote::{format_ident, quote};
use syn::ext::IdentExt;
use syn::visit_mut::{self, VisitMut};
use syn::{ItemStruct, Visibility, parse_macro_input, parse_quote};

/// Generate register metadata, access enums and lending cursors for a
/// non-generic `#[repr(C)]` struct. Fields default to whole-value handling.
/// Use `#[reg(indexed)]` for array elements, `#[reg(region)]` for delegation
/// and `#[reg(padding)]` for reserved space. `#[reg_block(backed)]` accesses
/// stored values directly unless a field opts out with `#[reg(manual)]`.
///
/// Start with `Block::access(request)` and call `next()` for a manual
/// block or `next_with(&mut instance)` for a backed block until it returns
/// `None`. For a fully automatic block use `apply(&mut instance)`.
///
/// Use `read_only` or `write_only` on the block or field to restrict access.
/// A field can opt back in with `read_write`. Partial writes preserve the
/// other bytes by default. Use `partial_write = "zero"` for write masks.
/// Stored fields can request `notify(read)`, `notify(write)` or both.
///
/// See the attribute reference in the `boreah` crate documentation for
/// combinations, naming options, layout placement and complete examples.
#[proc_macro_attribute]
pub fn reg_block(
    args: proc_macro::TokenStream,
    item: proc_macro::TokenStream,
) -> proc_macro::TokenStream {
    let item = parse_macro_input!(item as ItemStruct);
    match parse::parse(args.into(), item) {
        Ok(config) => expand(config).into(),
        Err(err) => err.into_compile_error().into(),
    }
}

impl Field {
    // Give every generated variant a description, even for private members
    // whose declarations need no documentation in the caller.
    fn variant_docs(&self) -> TokenStream {
        let docs = &self.docs;
        if docs.is_empty() {
            let doc = format!("The `{}` field.", self.member.unraw());
            quote!(#[doc = #doc])
        } else {
            quote!(#(#docs)*)
        }
    }
}

impl Config {
    fn block(&self) -> Ident {
        if self.module.is_some() {
            format_ident!("Block")
        } else {
            self.item.ident.clone()
        }
    }

    fn visibility(&self) -> Visibility {
        if self.module.is_some() {
            parse_quote!(pub)
        } else {
            self.item.vis.clone()
        }
    }

    fn manual(&self, dir: Access) -> impl Iterator<Item = (&Field, &Ident)> {
        self.fields
            .iter()
            .filter(|f| !f.is_backed())
            .filter_map(move |f| f.variant(dir).map(|name| (f, name)))
    }

    fn has_handles(&self) -> bool {
        self.fields.iter().any(|f| !f.is_backed())
    }

    fn type_alias(&self, field: &Field) -> Ident {
        let block = self.item.ident.unraw();
        format_ident!(
            "__Boreah{}_{}Type{}",
            block.to_string().len(),
            block,
            field.name
        )
    }

    fn field_type(&self, field: &Field) -> TokenStream {
        let alias = self.type_alias(field);
        if self.module.is_some() {
            quote!(super::#alias)
        } else {
            quote!(#alias)
        }
    }

    fn value_type(&self, field: &Field) -> TokenStream {
        let rt = &self.runtime;
        let ty = self.field_type(field);
        if field.indexed {
            quote!(<#ty as #rt::RegisterArray>::Element)
        } else {
            ty
        }
    }
}

// A free alias has no Self binding. Keep length expressions intact in the
// layout's impl, since macros can hide Self and local items can shadow its name.
struct AliasTypes<'a> {
    raw: &'a Ident,
    lengths: Vec<TokenStream>,
    in_expr: bool,
}

impl VisitMut for AliasTypes<'_> {
    fn visit_expr_mut(&mut self, expr: &mut syn::Expr) {
        let outer = self.in_expr;
        self.in_expr = true;
        visit_mut::visit_expr_mut(self, expr);
        self.in_expr = outer;
    }

    fn visit_type_array_mut(&mut self, array: &mut syn::TypeArray) {
        // A const argument can define local names used by a nested array.
        if self.in_expr {
            return visit_mut::visit_type_array_mut(self, array);
        }
        self.visit_type_mut(&mut array.elem);
        let raw = self.raw;
        let name = format_ident!("__BOREAH_LEN_{}", self.lengths.len());
        let len = &array.len;
        self.lengths
            .push(quote!(const #name: ::core::primitive::usize = #len;));
        array.len = parse_quote!(#raw::#name);
    }

    fn visit_path_mut(&mut self, path: &mut syn::Path) {
        if let Some(first) = path.segments.first_mut()
            && first.ident == "Self"
        {
            first.ident = self.raw.clone();
        }
        visit_mut::visit_path_mut(self, path);
    }

    // Items nested in const expressions have their own scope.
    fn visit_item_mut(&mut self, _: &mut syn::Item) {}
}

// Prefix generated local bindings with __ throughout the expansion. A bare
// pattern like `byte` can resolve to a constant from the caller's module.
// Keep all user paths (including super:: and array length expressions) in
// the declaration scope. Only the generated names cross module boundaries.
fn expand(config: Config) -> TokenStream {
    let mut item = config.item.clone();
    let original = &config.item.ident;
    let vis = &config.item.vis;
    if config.private {
        item.ident = format_ident!("__Boreah{}Layout", original);
        item.vis = Visibility::Inherited;
        item.attrs.push(parse_quote!(#[doc(hidden)]));
        item.attrs.push(parse_quote!(#[allow(dead_code)]));
    }
    let raw = &item.ident;
    // A local item in a const argument may shadow the source layout's name.
    let layout_alias = format_ident!("__Boreah{}Self", original);
    let mut types =
        AliasTypes { raw: &layout_alias, lengths: Vec::new(), in_expr: false };
    let mut aliases = Vec::new();
    let mut type_checks = Vec::new();
    let field_types = format_ident!("__Boreah{}FieldTypes", original);
    let mut associated_names = Vec::new();
    let mut associated_types = Vec::new();
    for field in &config.fields {
        let ident = config.type_alias(field);
        let ty = &field.ty;
        // Keep Self compiler-bound for types that never appear in a payload.
        // Manual values need direct aliases for rustc's private_interfaces lint.
        let alias_ty = match field.handling {
            Handling::Region | Handling::Backed { .. } => {
                let assoc = format_ident!("Field{}", associated_names.len());
                associated_names.push(assoc.clone());
                associated_types.push(ty);
                quote!(<#raw as #field_types>::#assoc)
            }
            Handling::ManualWhole { .. } => {
                let mut direct = ty.clone();
                types.visit_type_mut(&mut direct);
                quote!(#direct)
            }
        };
        aliases.push(
            quote!(#[allow(non_camel_case_types)] type #ident = #alias_ty;),
        );
        // Check identity in the layout's Self context. The function type is
        // invariant. Equal sizes alone can hide different strides or encodings.
        type_checks.push(quote! {
            let _: ::core::marker::PhantomData<fn(#ty) -> #ty> =
                ::core::marker::PhantomData::<fn(#ident) -> #ident>;
        });
    }
    let projections = (!associated_names.is_empty()).then(|| {
        quote! {
            #[allow(non_camel_case_types)]
            trait #field_types {
                #(type #associated_names;)*
            }
            impl #field_types for #raw {
                #(type #associated_names = #associated_types;)*
            }
        }
    });
    let lengths = types.lengths;
    let checks = item.fields.iter().map(|f| {
        let ty = &f.ty;
        let name = f.ident.as_ref().unwrap();
        quote! {
            ::core::assert!(::core::mem::size_of::<#ty>() > 0,
                ::core::concat!("zero-sized register block member: ", ::core::stringify!(#name)));
        }
    });
    let layout = layout::generate(&config, raw);
    let access = access::generate(&config);
    let cursor = cursor::generate(&config);
    let api = quote!(#layout #access #cursor);
    let api = if let Some(module) = &config.module {
        let block = if config.private {
            let docs =
                config.item.attrs.iter().filter(|a| a.path().is_ident("doc"));
            quote! {
                /// Opaque layout for addressing and nesting this register block.
                #(#docs)*
                #[repr(transparent)]
                pub struct Block { inner: super::#raw }
            }
        } else {
            let export = child_visibility(vis);
            quote!(#[allow(unused_imports)] #export use super::#original as Block;)
        };
        quote! {
            /// Register layout, field identities and request cursors.
            #vis mod #module { #block #api }
        }
    } else {
        api
    };
    quote! {
        #item
        #[allow(non_camel_case_types)] type #layout_alias = #raw;
        impl #raw {
            #(#lengths)*
            const __BOREAH_CHECK_MEMBERS: () = {
                #(#checks)*
                #(#type_checks)*
            };
        }
        const _: () = #raw::__BOREAH_CHECK_MEMBERS;
        #projections
        #(#aliases)*
        #api
    }
}

// A re-export may be no more visible than the original layout.
fn child_visibility(vis: &Visibility) -> TokenStream {
    match vis {
        Visibility::Inherited => quote!(pub(super)),
        Visibility::Restricted(r) if r.path.is_ident("self") => {
            quote!(pub(super))
        }
        Visibility::Restricted(r) if r.path.segments[0].ident == "super" => {
            let path = &r.path;
            quote!(pub(in super::#path))
        }
        _ => quote!(#vis),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_layout_forwards_struct_docs_to_block() {
        let config = parse::parse(
            quote!(layout = "private"),
            parse_quote! {
                /// Opaque register block docs.
                #[repr(C)]
                pub struct Opaque {
                    a: u32,
                }
            },
        )
        .unwrap();
        let generated: syn::File = syn::parse2(expand(config)).unwrap();
        let module = generated
            .items
            .iter()
            .find_map(|item| match item {
                syn::Item::Mod(m) if m.ident == "opaque" => Some(m),
                _ => None,
            })
            .unwrap();
        let block = module
            .content
            .as_ref()
            .unwrap()
            .1
            .iter()
            .find_map(|item| match item {
                syn::Item::Struct(s) if s.ident == "Block" => Some(s),
                _ => None,
            })
            .unwrap();
        assert!(block.attrs.iter().any(|attr| {
            attr.path().is_ident("doc")
                && quote!(#attr)
                    .to_string()
                    .contains("Opaque register block docs.")
        }));
    }
}
