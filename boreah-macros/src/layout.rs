//! Target-evaluated layout queries and the pure part decoder.

use crate::Config;
use proc_macro2::{Ident, TokenStream};
use quote::{format_ident, quote};
use syn::ext::IdentExt;

pub fn generate(cfg: &Config, raw: &Ident) -> TokenStream {
    let field = &cfg.names.field;
    let block = cfg.block();
    let vis = cfg.visibility();
    let layout = if cfg.module.is_some() {
        quote!(super::#raw)
    } else {
        quote!(#raw)
    };
    let mut variants = Vec::new();
    let mut names = Vec::new();
    let mut offsets = Vec::new();
    let mut sizes = Vec::new();
    let mut checks = Vec::new();
    let mut bounds = Vec::new();
    let mut lookup = Vec::new();
    let mut parts = Vec::new();
    let mut scratch = Vec::new();
    let mut widths = Vec::new();
    let mut gaps = Vec::new();
    let mut identities = Vec::new();
    for (i, f) in cfg.fields.iter().enumerate() {
        let member = &f.member;
        let name = &f.name;
        let docs = &f.docs;
        let spelling = member.unraw().to_string();
        let ty = cfg.field_type(f);
        let value = cfg.value_type(f);
        let start = format_ident!("__START_{i}");
        let last = format_ident!("__LAST_{i}");
        let stride = quote!(::core::mem::size_of::<#value>());
        variants.push(quote!(#(#docs)* #name));
        names.push(quote!(Self::#name => #spelling));
        offsets.push(quote!(Self::#name => ::core::mem::offset_of!(#layout, #member)));
        sizes.push(quote!(Self::#name => ::core::mem::size_of::<#ty>()));
        if f.indexed {
            checks.push(quote! {
                const _: () = ::core::assert!(<#ty as ::boreah::RegisterArray>::COUNT > 0 && #stride > 0,
                    ::core::concat!("empty array or zero-sized element: ", #spelling));
            });
        }
        if f.automatic {
            checks.push(quote! {
                const _: () = {
                    fn check<T: ::core::marker::Copy + ::boreah::RegisterValue>() {}
                    let _ = check::<#value>;
                    ::core::assert!(#stride == ::core::mem::size_of::<<#value as ::boreah::RegisterValue>::Bytes>());
                };
            });
        } else if !f.region {
            scratch.push(stride.clone());
        }
        bounds.push(quote! {
            const #start: usize = #field::#name.offset();
            const #last: usize = #start + #field::#name.size().saturating_sub(1);
        });
        lookup.push(quote!(#start..=#last => ::core::option::Option::Some(#field::#name)));
        parts.push(quote!(::core::option::Option::Some(#field::#name) =>
            ::boreah::engine::Part::field(#field::#name, pos - #field::#name.offset(), #stride, remaining)));
        gaps.push(quote! {
            if pos < #field::#name.offset() {
                return ::core::option::Option::Some(::boreah::engine::Part::padding(pos, #field::#name.offset(), remaining));
            }
        });
        identities.push(quote!(#field::#name));
        widths.push(quote!(#field::#name.size()));
    }
    let max = maximum(&widths);
    let bound = maximum(&scratch);
    quote! {
        #(#checks)*
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        #vis enum #field { #(#variants,)* }
        impl #field {
            pub const fn name(self) -> &'static str { match self { #(#names,)* } }
            pub const fn offset(self) -> usize { match self { #(#offsets,)* } }
            pub const fn size(self) -> usize { match self { #(#sizes,)* } }
            pub const fn range(self) -> ::core::ops::Range<usize> {
                self.offset()..self.offset() + self.size()
            }
        }
        impl #block {
            pub const SIZE: usize = ::core::mem::size_of::<Self>();
            pub const MAX_FIELD_SIZE: usize = #max;
            pub const SCRATCH_SIZE: usize = #bound;
            pub const HAS_PADDING: bool = 0usize #(+ #widths)* < Self::SIZE;
            pub const FIELDS: &'static [#field] = &[#(#identities,)*];

            #[inline]
            pub const fn locate(pos: usize) -> ::core::option::Option<#field> {
                #(#bounds)*
                match pos {
                    #(#lookup,)*
                    _ => ::core::option::Option::None,
                }
            }

            #[inline]
            const fn __boreah_part(pos: usize, remaining: usize) -> ::core::option::Option<::boreah::engine::Part<#field>> {
                if remaining == 0 || pos >= Self::SIZE {
                    return ::core::option::Option::None;
                }
                ::core::option::Option::Some(match Self::locate(pos) {
                    #(#parts,)*
                    ::core::option::Option::None => {
                        #(#gaps)*
                        ::boreah::engine::Part::padding(pos, Self::SIZE, remaining)
                    }
                })
            }
        }
    }
}

fn maximum(values: &[TokenStream]) -> TokenStream {
    quote!({
        let max = 0usize;
        #(let max = if #values > max { #values } else { max };)*
        max
    })
}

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
                syn::ImplItem::Fn(method) if method.sig.ident == "locate" => Some(method),
                _ => None,
            })
        })
        .unwrap();
    let Some(syn::Stmt::Expr(syn::Expr::Match(dispatch), _)) = lookup.block.stmts.last() else {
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
