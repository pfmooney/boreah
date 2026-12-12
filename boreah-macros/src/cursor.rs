//! Layout-specific dispatch. All byte movement and phase state live in Engine.

use crate::{Config, Field, access};
use proc_macro2::TokenStream;
use quote::quote;

pub fn generate(cfg: &Config) -> TokenStream {
    let block = cfg.block();
    let vis = cfg.visibility();
    let names = &cfg.names;
    let cursor = &names.cursor;
    let borrowed = &names.borrowed_cursor;
    let field = &names.field;
    let params = access::parameters(false);
    let defaults = access::parameters(true);
    let owned = quote!([u8; #block::SCRATCH_SIZE]);
    let request = quote!(::boreah::Request<'a, __I, __D, __S>);
    let methods = methods(cfg);
    quote! {
        #vis struct #cursor<'a, #defaults, __B = #owned, const __EXPOSE: bool = false> {
            inner: ::boreah::engine::Engine<'a, #field, __I, __D, __S, __B>,
        }

        #vis type #borrowed<'a, 's, __I = usize, __D = [u8], __S = [u8]> =
            #cursor<'a, __I, __D, __S, &'s mut #owned>;

        impl #block {
            pub fn access<'a, #params>(request: #request) -> #cursor<'a, __I, __D, __S> {
                #cursor { inner: ::boreah::engine::Engine::new(request, Self::SIZE, [0; Self::SCRATCH_SIZE]) }
            }
            pub fn access_with_scratch<'a, 's, #params>(request: #request, scratch: &'s mut #owned)
                -> #borrowed<'a, 's, __I, __D, __S>
            {
                #cursor { inner: ::boreah::engine::Engine::new(request, Self::SIZE, scratch) }
            }
        }

        impl<'a, #params, __B: ::core::convert::AsMut<[u8]>, const __EXPOSE: bool>
            #cursor<'a, __I, __D, __S, __B, __EXPOSE>
        {
            pub fn has_remainder(&self) -> bool { self.inner.has_remainder() }
            #[must_use]
            pub fn into_remainder(self) -> ::core::option::Option<#request> { self.inner.into_remainder() }
            pub fn all_handled(&self) -> bool { self.inner.all_handled() }
        }
        impl<'a, #params, __B: ::core::convert::AsMut<[u8]>> #cursor<'a, __I, __D, __S, __B> {
            pub fn with_padding_fill(mut self, byte: u8) -> Self {
                self.inner.configure(byte);
                self
            }
            pub fn expose_padding(mut self) -> #cursor<'a, __I, __D, __S, __B, true> {
                self.inner.configure(0);
                #cursor { inner: self.inner }
            }
        }
        #methods
    }
}

fn methods(cfg: &Config) -> TokenStream {
    let block = cfg.block();
    let names = &cfg.names;
    let cursor = &names.cursor;
    let field = &names.field;
    let step = &names.step;
    let exposed = &names.exposed_step;
    let params = access::parameters(false);
    let args = cfg.has_handles().then(|| quote!(<'step, __I, __D, __S>));
    let (method, regs) = if cfg.backed {
        (quote!(next_with), quote!(, regs: &mut #block))
    } else {
        (quote!(next), quote!())
    };
    let automatic = cfg.backed
        && !cfg.has_handles()
        && !cfg.fields.iter().any(|f| f.notify_read || f.notify_write);
    let apply = automatic.then(|| {
        quote! {
            pub fn apply(&mut self, regs: &mut #block) {
                let _ = self.next_with(regs);
            }
        }
    });
    // Specialize the same loop for each padding policy. There is no
    // intermediate step enum or runtime mode test.
    let modes = [false, true].map(|expose| {
        let (result, padding, extra) = if expose {
            (quote!(#exposed<'step, __I, __D, __S>), quote! {
                return ::core::option::Option::Some(if self.inner.is_read() {
                    #exposed::ReadPadding(self.inner.read_padding(part))
                } else {
                    #exposed::WritePadding(self.inner.write_padding(part))
                });
            }, None)
        } else {
            (quote!(#step #args), quote!(self.inner.padding(part);), apply.as_ref())
        };
        let output = if expose { exposed } else { step };
        let arms = cfg.fields.iter().map(|f| {
            let name = &f.name;
            let read = action(cfg, f, output, true);
            let write = action(cfg, f, output, false);
            let zero = f.zero;
            let condition = if f.automatic || f.region || f.read.is_none() || f.write.is_none() {
                quote!(self.inner.is_read())
            } else {
                quote!(self.inner.read_phase(part, #zero))
            };
            quote! {
                ::core::option::Option::Some(#field::#name) => {
                    if #condition { #read } else { #write }
                }
            }
        });
        quote! {
            impl<'a, #params, __B: ::core::convert::AsMut<[u8]>> #cursor<'a, __I, __D, __S, __B, #expose> {
                #extra
                #[inline]
                #[allow(clippy::should_implement_trait, clippy::never_loop)]
                pub fn #method<'step>(&'step mut self #regs) -> ::core::option::Option<#result> {
                    loop {
                        let part = self.inner.advance(#block::__boreah_part)?;
                        match part.field {
                            #(#arms,)*
                            ::core::option::Option::None if #block::HAS_PADDING => { #padding }
                            ::core::option::Option::None => ::core::unreachable!("contiguous block"),
                        }
                    }
                }
            }
        }
    });
    quote!(#(#modes)*)
}

fn action(cfg: &Config, f: &Field, output: &proc_macro2::Ident, read: bool) -> TokenStream {
    let names = &cfg.names;
    let Some(variant) = (if read { &f.read } else { &f.write }) else {
        let byte = f.fill;
        return if read {
            quote!(self.inner.fill(part, #byte);)
        } else {
            quote!(self.inner.acknowledge(part);)
        };
    };
    if f.automatic {
        let member = &f.member;
        let subscript = f.indexed.then(|| quote!([part.index]));
        let place = quote!(regs.#member #subscript);
        let zero = f.zero;
        let transfer = if read {
            quote!(self.inner.load(part, #place);)
        } else {
            quote! {
                #place = self.inner.store(part, #zero, || #place);
                self.inner.acknowledge(part);
            }
        };
        let enabled = if read { f.notify_read } else { f.notify_write };
        let notify = enabled.then(|| {
            let name = &names.notify;
            let variant = access::notification(f, read);
            let index = f.indexed.then(|| quote!((part.index)));
            quote!(return ::core::option::Option::Some(#output::Notify(#name::#variant #index));)
        });
        return quote!(#transfer #notify);
    }

    let (direction, access) = if read {
        (quote!(Read), &names.read)
    } else {
        (quote!(Write), &names.write)
    };
    let handle = match (read, f.region) {
        (true, true) => quote!(read_region),
        (false, true) => quote!(write_region),
        (true, false) => quote!(target),
        (false, false) => quote!(input),
    };
    let index = f.indexed.then(|| quote!(part.index,));
    quote! {
        return ::core::option::Option::Some(#output::#direction(
            #access::#variant(#index self.inner.#handle(part))
        ));
    }
}
