// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Layout-specific dispatch. The runtime owns the cursor, its loop and all
//! byte movement.
//!
//! Each arm takes the direction state by value. Automatic transfers
//! return it to the loop. A step can consume it to lend a handle.

use crate::{Access, Config, Field, Handling, access};
use proc_macro2::{Ident, TokenStream};
use quote::quote;

pub fn generate(cfg: &Config) -> TokenStream {
    let rt = &cfg.runtime;
    let block = cfg.block();
    let names = &cfg.names;
    let field = &names.field;
    let params = access::parameters(rt, false);
    let owned = quote!([::core::primitive::u8; #block::SCRATCH_SIZE]);
    let request = quote!(#rt::Request<'a, __I, __D, __S>);
    let gat = quote!(
        'a,
        __I: #rt::AccessIndex,
        __D: #rt::ByteSink + ?::core::marker::Sized + 'a,
        __S: #rt::ByteSource + ?::core::marker::Sized + 'a
    );
    let access_type = |dir| {
        let name = names.access(dir);
        let args = cfg.manual(dir).next().map(|_| quote!(<'a, __I, __D, __S>));
        quote!(#name #args)
    };
    let read_type = access_type(Access::Read);
    let write_type = access_type(Access::Write);
    let (notify, instance) = if cfg.backed {
        let notify = &names.notify;
        (quote!(#notify), quote!(Self))
    } else {
        (quote!(::core::convert::Infallible), quote!(()))
    };
    let automatic = (cfg.backed
        && !cfg.has_handles()
        && !cfg
            .fields
            .iter()
            .any(|f| f.notifies(Access::Read) || f.notifies(Access::Write)))
    .then(|| quote!(impl #rt::Automatic for #block {}));

    let bounds = quote!(
        's,
        __I: #rt::AccessIndex,
        __D: #rt::ByteSink + ?::core::marker::Sized + 's,
        __S: #rt::ByteSource + ?::core::marker::Sized + 's,
        __B: ::core::convert::AsMut<[::core::primitive::u8]>
    );
    let step = quote!(#rt::CursorStep<'s, Self, __I, __D, __S>);
    let reader = quote!(#rt::engine::Reader<'s, #field, __I, __D, __S, __B>);
    let writer = quote!(#rt::engine::Writer<'s, #field, __I, __D, __S, __B>);
    let part = quote!(#rt::engine::Part<#field>);
    let reads = cfg.fields.iter().map(|f| dispatch(cfg, f, Access::Read));
    let writes = cfg.fields.iter().map(|f| dispatch(cfg, f, Access::Write));

    quote! {
        impl #block {
            /// Create a cursor with inline scratch. Check `has_remainder()` before
            /// the first step if the whole transfer must fit in this block.
            pub fn access<'a, #params>(__request: #request) -> #rt::Cursor<'a, Self, __I, __D, __S> {
                <Self as #rt::RegBlock>::access(__request)
            }
            /// Create a cursor using a caller-supplied array of `SCRATCH_SIZE` bytes.
            /// Its initial contents can be arbitrary. Its final contents are unspecified.
            pub fn access_with_scratch<'a, 's, #params>(__request: #request, __scratch: &'s mut #owned)
                -> #rt::BorrowedCursor<'a, 's, Self, __I, __D, __S>
            {
                <Self as #rt::RegBlock>::access_with_scratch(__request, __scratch)
            }
        }

        impl #rt::RegBlock for #block {
            type Field = #field;
            type Read<#gat> = #read_type;
            type Write<#gat> = #write_type;
            type Notify = #notify;
            type Instance = #instance;
            type Scratch = #owned;
            const SIZE: ::core::primitive::usize = #block::SIZE;
            #[doc(hidden)]
            type __Dispatch = Self;
        }

        #[doc(hidden)]
        impl #rt::engine::Dispatch<Self> for #block {
            #[inline]
            fn part(
                __pos: ::core::primitive::usize,
                __remaining: ::core::primitive::usize,
            ) -> ::core::option::Option<#part> {
                Self::__boreah_part(__pos, __remaining)
            }

            #[inline]
            fn read<#bounds>(
                mut __reader: #reader,
                __part: #part,
                __field: #field,
                __regs: &mut #instance,
            ) -> ::core::ops::ControlFlow<#step, #reader> {
                match __field { #(#reads)* }
            }

            #[inline]
            fn write<#bounds>(
                mut __writer: #writer,
                __part: #part,
                __field: #field,
                __regs: &mut #instance,
            ) -> ::core::ops::ControlFlow<#step, #writer> {
                match __field { #(#writes)* }
            }
        }

        #automatic
    }
}

fn side(dir: Access) -> TokenStream {
    match dir {
        Access::Read => quote!(__reader),
        Access::Write => quote!(__writer),
    }
}

fn dispatch(cfg: &Config, f: &Field, dir: Access) -> TokenStream {
    let rt = &cfg.runtime;
    let field = &cfg.names.field;
    let name = &f.name;
    let side = side(dir);
    let flow = quote!(::core::ops::ControlFlow);
    let body = if f.variant(dir).is_none() {
        let byte = f.fill;
        match dir {
            Access::Read => {
                quote!({ #side.fill(__part, #byte); #flow::Continue(#side) })
            }
            Access::Write => {
                quote!({ #side.ignore(__part); #flow::Continue(#side) })
            }
        }
    } else if let Handling::Backed { zero, .. } = f.handling {
        let member = &f.member;
        let subscript = f.indexed.then(|| quote!([__part.index]));
        let place = quote!(__regs.#member #subscript);
        let transfer = match dir {
            Access::Read => quote!(#side.load(__part, #place);),
            Access::Write => {
                quote!(#place = #side.store(__part, #zero, || #place);)
            }
        };
        let result = if f.notifies(dir) {
            let notify = &cfg.names.notify;
            let variant = access::notification(f, dir);
            let index = f.indexed.then(|| quote!((__part.index)));
            quote!(#flow::Break(#rt::Step::Notify(#notify::#variant #index)))
        } else {
            quote!(#flow::Continue(#side))
        };
        quote!({ #transfer #result })
    } else {
        let step = lend(cfg, f, dir);
        quote!(#flow::Break(#step))
    };
    quote!(#field::#name => #body,)
}

// Consume the direction state to build the handle for a lent field.
fn lend(cfg: &Config, f: &Field, dir: Access) -> TokenStream {
    let rt = &cfg.runtime;
    let names = &cfg.names;
    let side = side(dir);
    let index = f.indexed.then(|| quote!(__part.index,));
    let step = |direction: Access, variant: &Ident, handle: TokenStream| {
        let (step_variant, access_enum) = match direction {
            Access::Read => (quote!(Read), &names.read),
            Access::Write => (quote!(Write), &names.write),
        };
        quote!(#rt::Step::#step_variant(#access_enum::#variant(#index #side.#handle(__part))))
    };
    match (f.handling, dir, &f.read, &f.write) {
        (Handling::Region, Access::Read, Some(read), _) => {
            step(Access::Read, read, quote!(region))
        }
        (Handling::Region, Access::Write, _, Some(write)) => {
            step(Access::Write, write, quote!(region))
        }
        (Handling::ManualWhole { .. }, Access::Read, Some(read), _) => {
            step(Access::Read, read, quote!(target))
        }
        (Handling::ManualWhole { zero }, Access::Write, read, Some(write)) => {
            let input = step(Access::Write, write, quote!(input));
            match read {
                Some(read) if !zero => {
                    let merge = step(Access::Read, read, quote!(merge));
                    quote!(if #side.read_phase(__part) { #merge } else { #input })
                }
                _ => input,
            }
        }
        _ => {
            unreachable!("only enabled manual fields and regions lend handles")
        }
    }
}
