// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Generate exactly the variants a consumer can observe.

use crate::{Access, Config, Field, Handling};
use proc_macro2::{Ident, TokenStream};
use quote::{format_ident, quote, quote_spanned};
use syn::spanned::Spanned;

pub fn generate(cfg: &Config) -> TokenStream {
    let read = direction(cfg, Access::Read);
    let write = direction(cfg, Access::Write);
    let notify = cfg.backed.then(|| notifications(cfg));
    let aliases = aliases(cfg);
    quote!(#read #write #notify #aliases)
}

pub fn parameters(rt: &TokenStream, defaults: bool) -> TokenStream {
    let index = defaults.then(|| quote!(= ::core::primitive::usize));
    let bytes = defaults.then(|| quote!(= [::core::primitive::u8]));
    quote!(
        __I: #rt::AccessIndex #index,
        __D: #rt::ByteSink + ?::core::marker::Sized #bytes,
        __S: #rt::ByteSource + ?::core::marker::Sized #bytes
    )
}

pub fn alias_defaults() -> TokenStream {
    quote!(
        __I = ::core::primitive::usize,
        __D = [::core::primitive::u8],
        __S = [::core::primitive::u8]
    )
}

fn direction(cfg: &Config, dir: Access) -> TokenStream {
    let rt = &cfg.runtime;
    let vis = cfg.visibility();
    let field = &cfg.names.field;
    let name = cfg.names.access(dir);
    let entries: Vec<_> = cfg.manual(dir).collect();
    let (description, method_doc, method, args, call) = match dir {
        Access::Read => (
            "Manual reads, including the first phase of partial read-modify-write operations.",
            "Supply a repeated byte for the entire value or requested region.",
            quote!(fill),
            quote!(, __byte: ::core::primitive::u8),
            quote!(__handle.fill(__byte)),
        ),
        Access::Write => (
            "Manual writes, with a complete register value or the requested part of a region.",
            "Acknowledge the write without applying it to the device.",
            quote!(ignore),
            quote!(),
            quote!(__handle.ignore()),
        ),
    };

    let variants = entries.iter().map(|&(f, variant)| {
        let value = cfg.value_type(f);
        // Attribute the public payload to the source type so that rustc reports
        // private_interfaces even across an external macro expansion.
        let span = f.ty.span();
        let rt: TokenStream = rt
            .clone()
            .into_iter()
            .map(|mut token| {
                token.set_span(span);
                token
            })
            .collect();
        let handle = match (f.handling, dir) {
            (Handling::Region, Access::Read) => {
                quote_spanned!(span=> #rt::ReadRegion<'a, __I, __D, __S>)
            }
            (Handling::Region, Access::Write) => {
                quote_spanned!(span=> #rt::WriteRegion<'a, __I, __D, __S>)
            }
            (Handling::ManualWhole { .. }, Access::Read) => {
                quote_spanned!(span=> #rt::ReadTarget<'a, #value, __I, __D, __S>)
            }
            (Handling::ManualWhole { .. }, Access::Write) => {
                quote_spanned!(span=> #rt::WriteSource<'a, #value, __I, __D, __S>)
            }
            (Handling::Backed { .. }, _) => unreachable!("manual entries exclude backed fields"),
        };
        let docs = f.variant_docs();
        let index = f.indexed.then(|| quote!(::core::primitive::usize,));
        quote!(#docs #variant(#index #handle))
    });
    let fields = entries.iter().map(|&(f, variant)| {
        let id = &f.name;
        quote!(Self::#variant(..) => #field::#id)
    });
    let indices = entries.iter().map(|&(f, variant)| {
        if f.indexed {
            quote!(Self::#variant(__index, _) => ::core::option::Option::Some(*__index))
        } else {
            quote!(Self::#variant(_) => ::core::option::Option::None)
        }
    });
    let debug = entries.iter().map(|&(f, variant)| {
        let binding = f.indexed.then(|| quote!(__index,));
        let index_debug = f.indexed.then(|| quote!(.field("index", __index)));
        quote! {
            Self::#variant(#binding __handle) => __fmt
                .debug_struct(::core::stringify!(#variant))
                #index_debug
                .field("handle", __handle)
                .finish()
        }
    });
    let actions = entries
        .iter()
        .map(|&(_, variant)| quote!(Self::#variant(.., __handle) => #call));

    let (decl, generics, usage, by_ref) = if entries.is_empty() {
        (quote!(), quote!(), quote!(), quote!(*self))
    } else {
        let defaults = parameters(rt, true);
        let params = parameters(rt, false);
        (
            quote!(<'a, #defaults>),
            quote!(<'a, #params>),
            quote!(<'a, __I, __D, __S>),
            quote!(self),
        )
    };
    quote! {
        #[doc = #description]
        #[must_use]
        #vis enum #name #decl { #(#variants,)* }

        impl #generics #name #usage {
            /// Identify the field without consuming its handle.
            pub const fn field(&self) -> #field { match #by_ref { #(#fields,)* } }
            /// Return the zero-based array index for an indexed field, or `None`.
            pub const fn index(&self) -> ::core::option::Option<::core::primitive::usize> { match #by_ref { #(#indices,)* } }
            #[doc = #method_doc]
            pub fn #method(self #args) { match self { #(#actions,)* } }
        }
        impl #generics ::core::fmt::Debug for #name #usage {
            fn fmt(&self, __fmt: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                match #by_ref { #(#debug,)* }
            }
        }
    }
}

pub fn notification(f: &Field, dir: Access) -> Ident {
    let suffix = match dir {
        Access::Read => "Read",
        Access::Write => "Written",
    };
    format_ident!("{}{}", f.name, suffix)
}

fn notifications(cfg: &Config) -> TokenStream {
    let vis = cfg.visibility();
    let field = &cfg.names.field;
    let name = &cfg.names.notify;
    let entries: Vec<_> = cfg
        .fields
        .iter()
        .flat_map(|f| {
            [Access::Read, Access::Write]
                .into_iter()
                .filter(|&dir| f.notifies(dir))
                .map(move |dir| (f, notification(f, dir)))
        })
        .collect();
    let variants = entries.iter().map(|(f, variant)| {
        let docs = f.variant_docs();
        let payload = f.indexed.then(|| quote!((::core::primitive::usize)));
        quote!(#docs #variant #payload)
    });
    let fields = entries.iter().map(|(f, variant)| {
        let id = &f.name;
        let wildcard = f.indexed.then(|| quote!((_)));
        quote!(Self::#variant #wildcard => #field::#id)
    });
    let indices = entries.iter().map(|(f, variant)| {
        if f.indexed {
            quote!(Self::#variant(__index) => ::core::option::Option::Some(__index))
        } else {
            quote!(Self::#variant => ::core::option::Option::None)
        }
    });
    quote! {
        /// Completed automatic accesses that requested a notification.
        /// A partial write produces only a write notification.
        #[derive(
            ::core::clone::Clone,
            ::core::marker::Copy,
            ::core::fmt::Debug,
            ::core::cmp::Eq,
            ::core::cmp::PartialEq
        )]
        #vis enum #name { #(#variants,)* }
        impl #name {
            /// Identify the field just read or written.
            pub const fn field(self) -> #field { match self { #(#fields,)* } }
            /// Return the zero-based array index for an indexed field, or `None`.
            pub const fn index(self) -> ::core::option::Option<::core::primitive::usize> { match self { #(#indices,)* } }
        }
    }
}

fn aliases(cfg: &Config) -> TokenStream {
    let rt = &cfg.runtime;
    let vis = cfg.visibility();
    let names = &cfg.names;
    let step = &names.step;
    let exposed = &names.exposed_step;
    let access = |dir| {
        let name = names.access(dir);
        let args = cfg.manual(dir).next().map(|_| quote!(<'a, __I, __D, __S>));
        quote!(#name #args)
    };
    let read = access(Access::Read);
    let write = access(Access::Write);
    let notify = if cfg.backed {
        let name = &names.notify;
        quote!(#name)
    } else {
        quote!(::core::convert::Infallible)
    };
    let defaults = alias_defaults();
    let params = cfg.has_handles().then(|| quote!(<'a, #defaults>));
    quote! {
        /// One operation yielded with automatic padding handling.
        #vis type #step #params = #rt::Step<#read, #write, #notify>;
        /// One operation yielded after calling `expose_padding()`.
        #vis type #exposed<'a, #defaults> =
            #rt::Step<#read, #write, #notify, #rt::Padding<'a, __I, __D, __S>>;
    }
}
