// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Resolve attribute defaults and validate the names that code generation will emit.

use std::collections::{HashMap, HashSet};

use heck::{ToSnakeCase, ToUpperCamelCase};
use proc_macro2::{Ident, TokenStream};
use quote::format_ident;
use syn::ext::IdentExt;
use syn::meta::ParseNestedMeta;
use syn::parse::Parser;
use syn::punctuated::Punctuated;
use syn::{
    Attribute, Error, Fields, ItemStruct, Lit, LitStr, Meta, Result, Token,
    Type,
};

pub(crate) struct Config {
    pub item: ItemStruct,
    pub module: Option<Ident>,
    pub private: bool,
    pub backed: bool,
    pub names: Names,
    pub fields: Vec<Field>,
    pub runtime: TokenStream,
}

// Follow a renamed dependency. The runtime declares `extern crate self as
// boreah`, so its own examples, benches and doctests can use `::boreah`.
fn runtime() -> TokenStream {
    match proc_macro_crate::crate_name("boreah") {
        Ok(proc_macro_crate::FoundCrate::Name(name)) => dependency_path(&name),
        _ => quote::quote!(::boreah),
    }
}

fn dependency_path(name: &str) -> TokenStream {
    // A Cargo alias can be a keyword in the caller's edition, e.g. gen in 2024.
    let name = format_ident!("r#{name}");
    quote::quote!(::#name)
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum Access {
    Read,
    Write,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Handling {
    ManualWhole { zero: bool },
    Backed { zero: bool, notify_read: bool, notify_write: bool },
    Region,
}

pub(crate) struct Names {
    pub read: Ident,
    pub write: Ident,
    pub field: Ident,
    pub notify: Ident,
    pub step: Ident,
    pub exposed_step: Ident,
}

impl Names {
    pub fn access(&self, dir: Access) -> &Ident {
        match dir {
            Access::Read => &self.read,
            Access::Write => &self.write,
        }
    }
}

pub(crate) struct Field {
    pub member: Ident,
    pub ty: Type,
    pub docs: Vec<Attribute>,
    pub name: Ident,
    // Enabled directions, including those handled by automatic storage.
    pub read: Option<Ident>,
    pub write: Option<Ident>,
    pub indexed: bool,
    pub handling: Handling,
    pub fill: u8,
}

impl Field {
    pub fn variant(&self, dir: Access) -> Option<&Ident> {
        match dir {
            Access::Read => self.read.as_ref(),
            Access::Write => self.write.as_ref(),
        }
    }

    pub fn is_backed(&self) -> bool {
        matches!(self.handling, Handling::Backed { .. })
    }

    pub fn notifies(&self, dir: Access) -> bool {
        match (self.handling, dir) {
            (Handling::Backed { notify_read, .. }, Access::Read) => notify_read,
            (Handling::Backed { notify_write, .. }, Access::Write) => {
                notify_write
            }
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Default)]
enum Direction {
    #[default]
    ReadWrite,
    ReadOnly,
    WriteOnly(Option<u8>),
}

fn option_key(
    meta: &ParseNestedMeta,
    seen: &mut HashSet<String>,
) -> Result<String> {
    let key = meta.path.require_ident()?.to_string();
    if !seen.insert(key.clone()) {
        return Err(meta.error(format!("duplicate `{key}` option")));
    }
    Ok(key)
}

fn set_direction(
    slot: &mut Option<Direction>,
    meta: ParseNestedMeta,
) -> Result<()> {
    if slot.is_some() {
        return Err(meta.error("conflicting access directions"));
    }
    *slot = Some(if meta.path.is_ident("write_only") {
        let mut fill = None;
        if meta.input.peek(syn::token::Paren) {
            meta.parse_nested_meta(|arg| {
                if !arg.path.is_ident("fill") || fill.is_some() {
                    return Err(arg.error("expected a single `fill = byte`"));
                }
                fill =
                    Some(match arg.value()?.parse::<Lit>()? {
                        Lit::Int(n) if matches!(n.suffix(), "" | "u8") => {
                            n.base10_parse()?
                        }
                        Lit::Byte(b) => b.value(),
                        _ => return Err(arg.error(
                            "expected a byte literal or integer from 0 to 255",
                        )),
                    });
                Ok(())
            })?;
        }
        Direction::WriteOnly(fill)
    } else if meta.path.is_ident("read_only") {
        Direction::ReadOnly
    } else {
        Direction::ReadWrite
    });
    Ok(())
}

// Case conversion can produce a keyword, an empty string or a leading digit.
// Report a diagnostic instead of panicking in Ident::new.
fn derived(source: &Ident, spelling: String, option: &str) -> Result<Ident> {
    let mut result = syn::parse_str::<Ident>(&spelling)
        .or_else(|_| syn::parse_str::<Ident>(&format!("r#{spelling}")))
        .map_err(|_| {
            Error::new(
                source.span(),
                format!("cannot derive a Rust identifier, specify `{option}`"),
            )
        })?;
    result.set_span(source.span());
    Ok(result)
}

fn unique(seen: &mut HashSet<String>, ident: &Ident, kind: &str) -> Result<()> {
    if !seen.insert(ident.unraw().to_string()) {
        return Err(Error::new(
            ident.span(),
            format!("duplicate {kind} `{ident}`"),
        ));
    }
    Ok(())
}

fn validate_layout(item: &ItemStruct) -> Result<()> {
    if !item.generics.params.is_empty() {
        return Err(Error::new_spanned(
            &item.generics,
            "register blocks cannot be generic",
        ));
    }
    if let Some(where_clause) = &item.generics.where_clause {
        return Err(Error::new_spanned(
            where_clause,
            "register blocks cannot have where clauses",
        ));
    }
    let Fields::Named(members) = &item.fields else {
        return Err(Error::new(
            item.ident.span(),
            "register blocks require named fields",
        ));
    };
    if members.named.is_empty() {
        return Err(Error::new(
            item.ident.span(),
            "register blocks cannot be empty",
        ));
    }

    // Preserve the original repr attributes. Rust checks the alignment and
    // packing values, including constraints on nested aligned types.
    let mut repr_c = false;
    for attr in item.attrs.iter().filter(|a| a.path().is_ident("repr")) {
        let hints = attr
            .parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)?;
        repr_c |= hints.iter().any(|hint| hint.path().is_ident("C"));
    }
    if !repr_c {
        return Err(Error::new(
            item.ident.span(),
            "register blocks require #[repr(C)]",
        ));
    }

    Ok(())
}

fn resolve_names(
    ident: &Ident,
    in_module: bool,
    backed: bool,
    mut overrides: HashMap<String, Ident>,
) -> Result<Names> {
    if !backed && let Some(notify) = overrides.get("notify") {
        return Err(Error::new(
            notify.span(),
            "`notify` requires a backed block",
        ));
    }

    let mut generated = HashSet::new();
    let prefix = if in_module {
        generated.insert("Block".to_owned());
        String::new()
    } else {
        let name = ident.unraw().to_string();
        generated.insert(name.clone());
        name
    };
    let mut resolve = |key: &str| -> Result<Ident> {
        let name = overrides.remove(key).unwrap_or_else(|| {
            format_ident!(
                "{}{}",
                prefix,
                key.to_upper_camel_case(),
                span = ident.span()
            )
        });
        if key != "notify" || backed {
            unique(&mut generated, &name, "generated type name")?;
        }
        Ok(name)
    };
    Ok(Names {
        read: resolve("read")?,
        write: resolve("write")?,
        field: resolve("field")?,
        notify: resolve("notify")?,
        step: resolve("step")?,
        exposed_step: resolve("exposed_step")?,
    })
}

pub(crate) fn parse(args: TokenStream, mut item: ItemStruct) -> Result<Config> {
    validate_layout(&item)?;
    let mut seen = HashSet::new();
    let mut module: Option<Ident> = None;
    let mut private = false;
    let mut backed = false;
    let mut direction = None;
    let mut overrides = HashMap::<String, Ident>::new();
    syn::meta::parser(|meta| {
        let key = option_key(&meta, &mut seen)?;
        match key.as_str() {
            "backed" => backed = true,
            "read_only" | "write_only" => set_direction(&mut direction, meta)?,
            "module" => module = Some(meta.value()?.parse()?),
            "layout" => {
                private =
                    match meta.value()?.parse::<LitStr>()?.value().as_str() {
                        "keep" => false,
                        "private" => true,
                        _ => {
                            return Err(meta.error(
                                "expected layout = \"keep\" or \"private\"",
                            ));
                        }
                    };
            }
            "read" | "write" | "field" | "notify" | "step" | "exposed_step" => {
                overrides.insert(key, meta.value()?.parse()?);
            }
            _ => return Err(meta.error("unknown reg_block option")),
        }
        Ok(())
    })
    .parse2(args)?;

    let ident = &item.ident;
    if private && backed {
        return Err(Error::new(
            ident.span(),
            "`backed` requires layout = \"keep\"",
        ));
    }
    if private && module.is_none() {
        module = Some(derived(
            ident,
            ident.unraw().to_string().to_snake_case(),
            "module",
        )?);
    }
    if !private
        && let Some(name) = &module
        && name.unraw() == ident.unraw()
    {
        return Err(Error::new(
            name.span(),
            "module name conflicts with register block",
        ));
    }
    let names = resolve_names(ident, module.is_some(), backed, overrides)?;
    let default = direction.unwrap_or_default();
    let mut fields = Vec::new();
    let mut identities = HashSet::new();
    let mut reads = HashSet::new();
    let mut writes = HashSet::new();
    for member in &mut item.fields {
        let Some(field) = parse_field(member, backed, default)? else {
            continue;
        };
        unique(&mut identities, &field.name, "field variant")?;
        if !field.is_backed() {
            if let Some(name) = &field.read {
                unique(&mut reads, name, "read variant")?;
            }
            if let Some(name) = &field.write {
                unique(&mut writes, name, "write variant")?;
            }
        }
        // Notifications append disjoint suffixes Read and Written to unique identities.
        fields.push(field);
    }
    Ok(Config {
        item,
        module,
        private,
        backed,
        names,
        fields,
        runtime: runtime(),
    })
}

#[derive(Default)]
struct RawField {
    seen: HashSet<String>,
    direction: Option<Direction>,
    name: Option<Ident>,
    read: Option<Ident>,
    write: Option<Ident>,
    partial_zero: Option<bool>,
    notify_read: bool,
    notify_write: bool,
    docs: Vec<Attribute>,
}

fn parse_field(
    field: &mut syn::Field,
    backed: bool,
    default: Direction,
) -> Result<Option<Field>> {
    let raw = extract_field_attrs(field)?;
    let member = field.ident.as_ref().expect("named fields");
    resolve_field(member, &field.ty, raw, backed, default)
}

fn extract_field_attrs(field: &mut syn::Field) -> Result<RawField> {
    let mut raw = RawField::default();
    for attr in &field.attrs {
        let path = attr.path();
        if path.is_ident("cfg") || path.is_ident("cfg_attr") {
            return Err(Error::new_spanned(
                attr,
                "conditional members are unsupported, gate separate block declarations with #[cfg]",
            ));
        }
        if path.is_ident("doc") {
            raw.docs.push(attr.clone());
        }
        if !path.is_ident("reg") {
            continue;
        }
        attr.parse_nested_meta(|meta| {
            let key = option_key(&meta, &mut raw.seen)?;
            match key.as_str() {
                "indexed" | "padding" | "region" => {}
                "manual" if meta.input.peek(syn::token::Paren) => {
                    return Err(meta.error("use `manual` for both directions"));
                }
                "manual" => {}
                "name" => raw.name = Some(meta.value()?.parse()?),
                "read_name" => raw.read = Some(meta.value()?.parse()?),
                "write_name" => raw.write = Some(meta.value()?.parse()?),
                "read_only" | "write_only" | "read_write" => {
                    set_direction(&mut raw.direction, meta)?;
                }
                "partial_write" => {
                    raw.partial_zero =
                        Some(match meta.value()?.parse::<LitStr>()?.value().as_str() {
                            "rmw" => false,
                            "zero" => true,
                            _ => {
                                return Err(
                                    meta.error("expected partial_write = \"rmw\" or \"zero\"")
                                );
                            }
                        });
                }
                "notify" => meta.parse_nested_meta(|arg| {
                    let flag = if arg.path.is_ident("read") {
                        &mut raw.notify_read
                    } else if arg.path.is_ident("write") {
                        &mut raw.notify_write
                    } else {
                        return Err(arg.error("expected `read` or `write`"));
                    };
                    if *flag {
                        return Err(arg.error("duplicate notification direction"));
                    }
                    *flag = true;
                    Ok(())
                })?,
                _ => return Err(meta.error("unknown reg option")),
            }
            Ok(())
        })?;
    }
    field.attrs.retain(|attr| !attr.path().is_ident("reg"));
    Ok(raw)
}

fn resolve_field(
    member: &Ident,
    ty: &Type,
    raw: RawField,
    backed: bool,
    default: Direction,
) -> Result<Option<Field>> {
    let error = |message| Error::new(member.span(), message);
    if raw.seen.contains("padding") {
        if raw.seen.len() > 1 {
            return Err(error(
                "`padding` cannot be combined with other reg options",
            ));
        }
        return Ok(None);
    }

    let indexed = raw.seen.contains("indexed");
    let region = raw.seen.contains("region");
    let manual = raw.seen.contains("manual");
    let automatic = backed && !region && !manual;
    if manual && (!backed || region) {
        return Err(error("`manual` requires a backed whole field"));
    }
    if (raw.notify_read || raw.notify_write) && !automatic {
        return Err(error("`notify` requires an automatically stored field"));
    }
    if automatic && (raw.read.is_some() || raw.write.is_some()) {
        return Err(error(
            "`read_name` and `write_name` require manual access variants",
        ));
    }
    if region && raw.partial_zero.is_some() {
        return Err(error("`partial_write` cannot be applied to regions"));
    }

    let direction = raw.direction.unwrap_or(default);
    let readable = !matches!(direction, Direction::WriteOnly(_));
    let writable = !matches!(direction, Direction::ReadOnly);
    if !readable && (raw.read.is_some() || raw.notify_read) {
        return Err(error(
            "write-only fields cannot have `read_name` or `notify(read)`",
        ));
    }
    if !writable
        && (raw.write.is_some()
            || raw.notify_write
            || raw.partial_zero.is_some())
    {
        return Err(error(
            "read-only fields cannot have `write_name`, `notify(write)` or `partial_write`",
        ));
    }
    if !readable && raw.partial_zero == Some(false) {
        return Err(error(
            "write-only fields cannot use partial_write = \"rmw\"",
        ));
    }

    let fill = match (direction, default) {
        (Direction::WriteOnly(Some(byte)), _)
        | (Direction::WriteOnly(None), Direction::WriteOnly(Some(byte))) => {
            byte
        }
        _ => 0,
    };
    let name = match raw.name {
        Some(name) => name,
        None => derived(
            member,
            member.unraw().to_string().to_upper_camel_case(),
            "name",
        )?,
    };
    let handling = if region {
        Handling::Region
    } else {
        let zero = raw.partial_zero.unwrap_or(!readable);
        if automatic {
            Handling::Backed {
                zero,
                notify_read: raw.notify_read,
                notify_write: raw.notify_write,
            }
        } else {
            Handling::ManualWhole { zero }
        }
    };
    Ok(Some(Field {
        member: member.clone(),
        ty: ty.clone(),
        docs: raw.docs,
        read: readable.then(|| raw.read.unwrap_or_else(|| name.clone())),
        write: writable.then(|| raw.write.unwrap_or_else(|| name.clone())),
        name,
        indexed,
        handling,
        fill,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use quote::quote;
    use syn::parse_quote;

    #[test]
    fn keyword_dependency_uses_a_raw_identifier() {
        assert_eq!(
            dependency_path("gen").to_string(),
            quote!(::r#gen).to_string()
        );
    }

    #[test]
    fn resolve_directions_before_storage_and_notifications() {
        let config = parse(
            quote!(backed, write_only(fill = 0xab)),
            parse_quote! {
                #[repr(C, packed(2))]
                pub(crate) struct Queue {
                    /// Queue sizes
                    #[reg(indexed, notify(write))]
                    sizes: Sizes,
                    #[reg(manual, write_only)]
                    flags: u16,
                    #[reg(write_only(fill = 1), region)]
                    window: Window,
                    #[reg(read_only, notify(read))]
                    events: u16,
                    #[reg(read_write, manual, read_name = Status, write_name = Ack)]
                    irq: u16,
                    #[reg(padding)]
                    gap: u16,
                }
            },
        )
        .unwrap();
        let [sizes, flags, window, events, irq] = config.fields.as_slice()
        else {
            panic!()
        };
        assert!(sizes.indexed);
        assert_eq!(
            sizes.handling,
            Handling::Backed {
                zero: true,
                notify_read: false,
                notify_write: true,
            }
        );
        assert!(sizes.read.is_none() && sizes.write.is_some());
        assert_eq!(sizes.docs.len(), 1);
        assert_eq!((sizes.fill, flags.fill, window.fill), (0xab, 0xab, 1));
        assert_eq!(flags.handling, Handling::ManualWhole { zero: true });
        assert_eq!(window.handling, Handling::Region);
        assert_eq!(
            events.handling,
            Handling::Backed {
                zero: false,
                notify_read: true,
                notify_write: false,
            }
        );
        assert!(events.write.is_none());
        assert_eq!(irq.read.as_ref().unwrap(), "Status");
        assert_eq!(irq.write.as_ref().unwrap(), "Ack");
        assert_eq!(irq.handling, Handling::ManualWhole { zero: false });
        assert_eq!(config.item.fields.len(), 6);
        assert!(
            config
                .item
                .fields
                .iter()
                .flat_map(|f| &f.attrs)
                .all(|a| !a.path().is_ident("reg"))
        );
    }

    #[test]
    fn layout_and_access_names_are_independent() {
        let config = parse(
            quote!(layout = "private", read = Fetch),
            parse_quote! {
                #[repr(C, align(16))]
                struct MyBank {
                    #[reg(read_name = Shared)]
                    event_count: u16,
                    #[reg(write_name = Shared)]
                    r#type: u32,
                }
            },
        )
        .unwrap();
        assert_eq!(config.module.unwrap(), "my_bank");
        assert_eq!(config.names.read, "Fetch");
        assert_eq!(config.fields[0].name, "EventCount");
        assert_eq!(config.fields[1].name, "Type");
    }

    #[test]
    fn reject_invalid_layouts_and_type_names() {
        for item in [
            "#[repr(C)] struct R<T> { x: T }",
            "#[repr(C)] struct R where u32: Copy { x: u32 }",
            "#[repr(C)] struct R(u16);",
            "#[repr(C)] struct R {}",
            "#[repr(packed)] struct R { x: u16 }",
            "#[repr(C)] struct R { #[cfg(test)] x: u16 }",
            "#[repr(C)] struct R { #[cfg_attr(test, allow(unused))] x: u16 }",
            "#[repr(C)] struct R { _1: u16 }",
            "#[repr(C)] struct R { _self: u16 }",
        ] {
            assert!(
                parse(quote!(), syn::parse_str(item).unwrap()).is_err(),
                "{item}"
            );
        }
        assert!(
            parse(
                quote!(layout = "private"),
                parse_quote!(
                    #[repr(C)]
                    struct _1 {
                        x: u16,
                    }
                )
            )
            .is_err()
        );
        for args in [
            quote!(module = R),
            quote!(module = bank, read = Block),
            quote!(read = R),
            quote!(field = RWrite),
            quote!(field = A, step = A),
            quote!(read = A, read = B),
            quote!(layout = "move"),
            quote!(layout = "private", backed),
            quote!(notify = Event),
            quote!(write_only, read_only),
            quote!(write_only(fill = 256)),
        ] {
            let item = parse_quote!(
                #[repr(C)]
                struct R {
                    x: u16,
                }
            );
            assert!(parse(args.clone(), item).is_err(), "{args}");
        }
    }

    #[test]
    fn reject_conflicts_in_each_variant_namespace() {
        for options in [
            quote!(name = Data),
            quote!(read_name = Data),
            quote!(write_name = Data),
            quote!(padding, indexed),
            quote!(padding, read_write),
            quote!(region, partial_write = "zero"),
            quote!(read_only, partial_write = "zero"),
            quote!(write_only, partial_write = "rmw"),
            quote!(write_only, read_name = Status),
            quote!(read_only, write_only),
            quote!(manual),
            quote!(notify(read)),
        ] {
            let item = parse_quote!(
                #[repr(C)]
                struct R {
                    data: u16,
                    #[reg(#options)]
                    x: u16,
                }
            );
            assert!(parse(quote!(), item).is_err(), "{options}");
        }
        for options in [
            quote!(manual(read)),
            quote!(region, manual),
            quote!(read_name = Status),
            quote!(notify(read, read)),
            quote!(notify(read), write_only),
            quote!(notify(write), manual),
            quote!(notify(read), region),
        ] {
            let item = parse_quote!(
                #[repr(C)]
                struct R {
                    #[reg(#options)]
                    x: u16,
                }
            );
            assert!(parse(quote!(backed), item).is_err(), "{options}");
        }
    }
}
