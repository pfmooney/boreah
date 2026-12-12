//! Generate exactly the variants a consumer can observe.

use crate::{Config, Field};
use proc_macro2::{Ident, TokenStream};
use quote::{format_ident, quote, quote_spanned};
use syn::spanned::Spanned;

pub fn generate(cfg: &Config) -> TokenStream {
    let read = direction(cfg, true);
    let write = direction(cfg, false);
    let notify = cfg.backed.then(|| notifications(cfg));
    let aliases = aliases(cfg);
    quote!(#read #write #notify #aliases)
}

pub fn parameters(defaults: bool) -> TokenStream {
    let index = defaults.then(|| quote!(= usize));
    let bytes = defaults.then(|| quote!(= [u8]));
    quote!(__I: ::boreah::AccessIndex #index,
        __D: ::boreah::ByteSink + ?::core::marker::Sized #bytes,
        __S: ::boreah::ByteSource + ?::core::marker::Sized #bytes)
}

fn direction(cfg: &Config, read: bool) -> TokenStream {
    let vis = cfg.visibility();
    let field = &cfg.names.field;
    let name = if read {
        &cfg.names.read
    } else {
        &cfg.names.write
    };
    let mut variants = Vec::new();
    let mut fields = Vec::new();
    let mut indices = Vec::new();
    let mut debug = Vec::new();
    let mut actions = Vec::new();
    let (method, args, call) = if read {
        (quote!(fill), quote!(, byte: u8), quote!(handle.fill(byte)))
    } else {
        (quote!(ignore), quote!(), quote!(handle.ignore()))
    };
    for (f, variant) in cfg.manual(read) {
        let value = cfg.value_type(f);
        // Attribute the public payload to the source type so that rustc reports
        // private_interfaces even across an external macro expansion.
        let span = f.ty.span();
        let handle = match (f.region, read) {
            (true, true) => quote_spanned!(span=> ::boreah::ReadRegion<'a, __I, __D, __S>),
            (true, false) => quote_spanned!(span=> ::boreah::WriteRegion<'a, __I, __D, __S>),
            (false, true) => quote_spanned!(span=> ::boreah::ReadTarget<'a, #value, __D, __I, __S>),
            (false, false) => {
                quote_spanned!(span=> ::boreah::WriteSource<'a, #value, __S, __I, __D>)
            }
        };
        let docs = &f.docs;
        let id = &f.name;
        let index = f.indexed.then(|| quote!(usize,));
        let binding = f.indexed.then(|| quote!(index,));
        let index_debug = f.indexed.then(|| quote!(.field("index", index)));
        variants.push(quote!(#(#docs)* #variant(#index #handle)));
        fields.push(quote!(Self::#variant(..) => #field::#id));
        indices.push(if f.indexed {
            quote!(Self::#variant(index, _) => ::core::option::Option::Some(*index))
        } else {
            quote!(Self::#variant(_) => ::core::option::Option::None)
        });
        debug.push(quote!(Self::#variant(#binding handle) =>
            fmt.debug_struct(::core::stringify!(#variant)) #index_debug .field("handle", handle).finish()));
        actions.push(quote!(Self::#variant(.., handle) => #call));
    }
    let (decl, generics, usage, by_ref) = if variants.is_empty() {
        (quote!(), quote!(), quote!(), quote!(*self))
    } else {
        let defaults = parameters(true);
        let params = parameters(false);
        (
            quote!(<'a, #defaults>),
            quote!(<'a, #params>),
            quote!(<'a, __I, __D, __S>),
            quote!(self),
        )
    };
    quote! {
        #[must_use]
        #vis enum #name #decl { #(#variants,)* }

        impl #generics #name #usage {
            pub const fn field(&self) -> #field { match #by_ref { #(#fields,)* } }
            pub const fn index(&self) -> ::core::option::Option<usize> { match #by_ref { #(#indices,)* } }
            pub fn #method(self #args) { match self { #(#actions,)* } }
        }
        impl #generics ::core::fmt::Debug for #name #usage {
            fn fmt(&self, fmt: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                match #by_ref { #(#debug,)* }
            }
        }
    }
}

pub fn notification(f: &Field, read: bool) -> Ident {
    let suffix = if read { "Read" } else { "Written" };
    format_ident!("{}{}", f.name, suffix)
}

fn notifications(cfg: &Config) -> TokenStream {
    let vis = cfg.visibility();
    let field = &cfg.names.field;
    let name = &cfg.names.notify;
    let mut variants = Vec::new();
    let mut fields = Vec::new();
    let mut indices = Vec::new();
    for f in &cfg.fields {
        for (read, enabled) in [(true, f.notify_read), (false, f.notify_write)] {
            if !enabled {
                continue;
            }
            let variant = notification(f, read);
            let docs = &f.docs;
            let id = &f.name;
            let payload = f.indexed.then(|| quote!((usize)));
            let wildcard = f.indexed.then(|| quote!((_)));
            variants.push(quote!(#(#docs)* #variant #payload));
            fields.push(quote!(Self::#variant #wildcard => #field::#id));
            indices.push(if f.indexed {
                quote!(Self::#variant(index) => ::core::option::Option::Some(index))
            } else {
                quote!(Self::#variant => ::core::option::Option::None)
            });
        }
    }
    quote! {
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        #vis enum #name { #(#variants,)* }
        impl #name {
            pub const fn field(self) -> #field { match self { #(#fields,)* } }
            pub const fn index(self) -> ::core::option::Option<usize> { match self { #(#indices,)* } }
        }
    }
}

fn aliases(cfg: &Config) -> TokenStream {
    let vis = cfg.visibility();
    let names = &cfg.names;
    let step = &names.step;
    let exposed = &names.exposed_step;
    let access = |name: &Ident, read| {
        let args = cfg.manual(read).next().map(|_| quote!(<'a, __I, __D, __S>));
        quote!(#name #args)
    };
    let read = access(&names.read, true);
    let write = access(&names.write, false);
    let notify = &names.notify;
    let params = cfg
        .has_handles()
        .then(|| quote!(<'a, __I = usize, __D = [u8], __S = [u8]>));
    let (plain, padded, types) = if cfg.backed {
        (
            quote!(BackedStep),
            quote!(ExposedBackedStep),
            quote!(#read, #write, #notify),
        )
    } else {
        (quote!(Step), quote!(ExposedStep), quote!(#read, #write))
    };
    quote! {
        #vis type #step #params = ::boreah::#plain<#types>;
        #vis type #exposed<'a, __I = usize, __D = [u8], __S = [u8]> =
            ::boreah::#padded<'a, #types, __I, __D, __S>;
    }
}
