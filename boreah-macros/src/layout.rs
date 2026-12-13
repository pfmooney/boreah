// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Target-evaluated layout queries and the pure part decoder.

use crate::{Config, Field, Handling};
use proc_macro2::{Ident, TokenStream};
use quote::{format_ident, quote};
use syn::ext::IdentExt;

pub fn generate(cfg: &Config, raw: &Ident) -> TokenStream {
    let field = &cfg.names.field;
    let block = cfg.block();
    let layout =
        if cfg.module.is_some() { quote!(super::#raw) } else { quote!(#raw) };
    let checks = member_checks(cfg);
    let field_enum = field_enum(cfg, &layout);
    let locate = locate_fn(cfg);
    let part = part_fn(cfg);

    let identities: Vec<_> = cfg
        .fields
        .iter()
        .map(|f| {
            let name = &f.name;
            quote!(#field::#name)
        })
        .collect();
    let widths: Vec<_> =
        identities.iter().map(|id| quote!(#id.size())).collect();
    let scratch: Vec<_> = cfg
        .fields
        .iter()
        .filter(|f| matches!(f.handling, Handling::ManualWhole { .. }))
        .map(|f| stride(cfg, f))
        .collect();
    let max = maximum(&widths);
    let bound = maximum(&scratch);

    quote! {
        #checks
        #field_enum
        impl #block {
            /// Byte size of the block, including all padding.
            pub const SIZE: ::core::primitive::usize = ::core::mem::size_of::<Self>();
            /// Largest non-padding field in bytes, counting each array in full, or zero.
            pub const MAX_FIELD_SIZE: ::core::primitive::usize = #max;
            /// Bytes of cursor scratch needed for the largest manual whole value.
            /// Indexed fields contribute one element. Regions and stored values contribute zero.
            pub const SCRATCH_SIZE: ::core::primitive::usize = #bound;
            /// Whether the block contains explicit or implicit padding.
            pub const HAS_PADDING: ::core::primitive::bool = 0usize #(+ #widths)* < Self::SIZE;
            /// Non-padding fields in declaration order, with one entry per array.
            pub const FIELDS: &'static [#field] = &[#(#identities,)*];

            #locate
            #part
        }
    }
}

fn stride(cfg: &Config, f: &Field) -> TokenStream {
    let value = cfg.value_type(f);
    quote!(::core::mem::size_of::<#value>())
}

fn member_checks(cfg: &Config) -> TokenStream {
    let rt = &cfg.runtime;
    let checks = cfg.fields.iter().map(|f| {
        let spelling = f.member.unraw().to_string();
        let ty = cfg.field_type(f);
        let value = cfg.value_type(f);
        let elem_stride = stride(cfg, f);
        let indexed = f.indexed.then(|| {
            quote! {
                const _: () = ::core::assert!(
                    <#ty as #rt::RegisterArray>::COUNT > 0 && #elem_stride > 0,
                    ::core::concat!("empty array or zero-sized element: ", #spelling)
                );
            }
        });
        let backed = f.is_backed().then(|| {
            quote! {
                const _: () = {
                    fn check<T: ::core::marker::Copy + #rt::RegisterValue>() {}
                    let _ = check::<#value>;
                    ::core::assert!(
                        #elem_stride == ::core::mem::size_of::<<#value as #rt::RegisterValue>::Bytes>()
                    );
                };
            }
        });
        quote!(#indexed #backed)
    });
    quote!(#(#checks)*)
}

fn field_enum(cfg: &Config, layout: &TokenStream) -> TokenStream {
    let vis = cfg.visibility();
    let field = &cfg.names.field;
    let variants = cfg.fields.iter().map(|f| {
        let docs = f.variant_docs();
        let name = &f.name;
        quote!(#docs #name)
    });
    let names = cfg.fields.iter().map(|f| {
        let name = &f.name;
        let spelling = f.member.unraw().to_string();
        quote!(Self::#name => #spelling)
    });
    let offsets = cfg.fields.iter().map(|f| {
        let name = &f.name;
        let member = &f.member;
        quote!(Self::#name => ::core::mem::offset_of!(#layout, #member))
    });
    let sizes = cfg.fields.iter().map(|f| {
        let name = &f.name;
        let ty = cfg.field_type(f);
        quote!(Self::#name => ::core::mem::size_of::<#ty>())
    });
    quote! {
        /// Identity of a non-padding field, independent of any request.
        #[derive(
            ::core::clone::Clone,
            ::core::marker::Copy,
            ::core::fmt::Debug,
            ::core::cmp::Eq,
            ::core::cmp::PartialEq
        )]
        #vis enum #field { #(#variants,)* }
        impl #field {
            /// Original member name, independent of any variant name overrides.
            pub const fn name(self) -> &'static ::core::primitive::str { match self { #(#names,)* } }
            /// Byte offset from the start of the block.
            pub const fn offset(self) -> ::core::primitive::usize { match self { #(#offsets,)* } }
            /// Size of the entire declared field in bytes, including all array elements.
            pub const fn size(self) -> ::core::primitive::usize { match self { #(#sizes,)* } }
            /// Half-open byte range of the field relative to the block.
            pub const fn range(self) -> ::core::ops::Range<::core::primitive::usize> {
                self.offset()..self.offset() + self.size()
            }
        }
    }
}

fn locate_fn(cfg: &Config) -> TokenStream {
    let field = &cfg.names.field;
    let bounds = cfg.fields.iter().enumerate().map(|(i, f)| {
        let name = &f.name;
        let start = format_ident!("__START_{i}");
        let last = format_ident!("__LAST_{i}");
        quote! {
            const #start: ::core::primitive::usize = #field::#name.offset();
            const #last: ::core::primitive::usize = #start + #field::#name.size().saturating_sub(1);
        }
    });
    let arms = cfg.fields.iter().enumerate().map(|(i, f)| {
        let name = &f.name;
        let start = format_ident!("__START_{i}");
        let last = format_ident!("__LAST_{i}");
        quote!(#start..=#last => ::core::option::Option::Some(#field::#name))
    });
    quote! {
        /// Find the field containing a byte offset. Padding and out-of-block
        /// offsets both return `None`.
        #[inline]
        pub const fn locate(__pos: ::core::primitive::usize) -> ::core::option::Option<#field> {
            #(#bounds)*
            match __pos {
                #(#arms,)*
                _ => ::core::option::Option::None,
            }
        }
    }
}

fn part_fn(cfg: &Config) -> TokenStream {
    let rt = &cfg.runtime;
    let field = &cfg.names.field;
    let parts = cfg.fields.iter().map(|f| {
        let name = &f.name;
        let elem_stride = stride(cfg, f);
        quote! {
            ::core::option::Option::Some(#field::#name) => #rt::engine::Part::field(
                #field::#name,
                __pos - #field::#name.offset(),
                #elem_stride,
                __remaining,
            )
        }
    });
    let gaps = cfg.fields.iter().map(|f| {
        let name = &f.name;
        quote! {
            if __pos < #field::#name.offset() {
                return ::core::option::Option::Some(
                    #rt::engine::Part::padding(__pos, #field::#name.offset(), __remaining),
                );
            }
        }
    });
    quote! {
        #[inline]
        const fn __boreah_part(
            __pos: ::core::primitive::usize,
            __remaining: ::core::primitive::usize,
        ) -> ::core::option::Option<#rt::engine::Part<#field>> {
            if __remaining == 0 || __pos >= Self::SIZE {
                return ::core::option::Option::None;
            }
            ::core::option::Option::Some(match Self::locate(__pos) {
                #(#parts,)*
                ::core::option::Option::None => {
                    #(#gaps)*
                    #rt::engine::Part::padding(__pos, Self::SIZE, __remaining)
                }
            })
        }
    }
}

fn maximum(values: &[TokenStream]) -> TokenStream {
    quote!({
        let __max = 0usize;
        #(let __max = if #values > __max { #values } else { __max };)*
        __max
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn indexed_arrays_emit_one_range_each() {
        let config = crate::parse::parse(
            quote::quote!(),
            syn::parse_quote! {
                #[repr(C)]
                struct Map {
                    #[reg(indexed)] counters: [u32; 65536],
                    #[reg(padding)] reserved: u16,
                    #[reg(indexed, region)] windows: Windows,
                }
            },
        )
        .unwrap();
        let generated: syn::File = syn::parse2(crate::expand(config)).unwrap();
        let lookup = generated
            .items
            .iter()
            .find_map(|item| {
                let syn::Item::Impl(block) = item else {
                    return None;
                };
                block.items.iter().find_map(|item| match item {
                    syn::ImplItem::Fn(method)
                        if method.sig.ident == "locate" =>
                    {
                        Some(method)
                    }
                    _ => None,
                })
            })
            .unwrap();
        let Some(syn::Stmt::Expr(syn::Expr::Match(dispatch), _)) =
            lookup.block.stmts.last()
        else {
            panic!("expected a range match in locate");
        };
        assert_eq!(dispatch.arms.len(), 3);
        assert!(
            dispatch.arms[..2]
                .iter()
                .all(|arm| matches!(arm.pat, syn::Pat::Range(_)))
        );
        assert!(matches!(dispatch.arms[2].pat, syn::Pat::Wild(_)));
    }
}
