//! Boreah splits a byte-addressed bus request into operations on a device's
//! registers. A guest can start halfway through a register, cross padding,
//! or touch several registers with one transfer. Describe the address map
//! once with [`#[reg_block]`](reg_block). Rust computes offsets and sizes
//! for the target, and your handler decides what each access does.
//!
//! The runtime uses `core`, needs no allocator, and never casts the guest's
//! bytes to a Rust struct. Use **manual** fields to model device behavior,
//! **backed** fields for ordinary storage, and **regions** to forward byte
//! ranges to another handler.
//!
//! # A write across two registers
//!
//! A guest writes two bytes at offset 1. The first byte replaces the second
//! byte of `control`. The second lands in the read-only `status` register.
//! The device should preserve the untouched byte of `control` and ignore
//! the write to `status`.
//!
//! ```
//! use boreah::{reg_block, Request, Step};
//!
//! #[reg_block]
//! #[repr(C)]
//! struct Port {
//!     control: u16,
//!     #[reg(read_only)]
//!     status: u16,
//! }
//!
//! let mut control = u16::from_ne_bytes([1, 2]);
//! let status = 7u16;
//! let mut cursor = Port::access(Request::write(1usize, &[3, 4])?);
//! assert!(!cursor.has_remainder());
//!
//! while let Some(step) = cursor.next() {
//!     match step {
//!         Step::Read(PortRead::Control(out)) => out.set(control),
//!         Step::Read(PortRead::Status(out)) => out.set(status),
//!         Step::Write(PortWrite::Control(input)) => control = input.get(),
//!     }
//! }
//! assert_eq!(control.to_ne_bytes(), [1, 3]);
//! # Ok::<_, boreah::RequestError>(())
//! ```
//!
//! The struct describes the layout. In manual mode you can keep state anywhere.
//! The macro generates `PortRead` and `PortWrite` with only the variants
//! your handler can receive. Here the cursor first asks for the old `control`
//! value, then offers the merged value. The final `next()` handles the ignored
//! write and returns `None`. There is no `PortWrite::Status` arm.
//!
//! **Drive the cursor to `None`.** Each step borrows it until the handle is
//! consumed or dropped. Construction and queries do no I/O. Stopping early
//! preserves completed transfers and leaves later bytes untouched.
//!
//! # Partial accesses and read side effects
//!
//! Whole-field handles always represent a complete value. A partial guest
//! read copies only the requested bytes to the guest. A full write supplies
//! the incoming value directly. A partial write defaults to read-modify-write
//! (RMW). Skipping the initial read also suppresses the dependent write.
//!
//! For a register that clears on read, use [`ReadTarget::is_rmw`] to avoid
//! clearing state while obtaining the old value for a write.
//!
//! ```
//! use boreah::{reg_block, Request, Step};
//!
//! #[reg_block]
//! #[repr(C)]
//! struct Events { pending: u16 }
//!
//! fn handle(pending: &mut u16, request: Request<'_>) {
//!     let mut cursor = Events::access(request);
//!     assert!(!cursor.has_remainder());
//!     while let Some(step) = cursor.next() {
//!         match step {
//!             Step::Read(EventsRead::Pending(out)) => {
//!                 let merging = out.is_rmw();
//!                 out.set(*pending);
//!                 if !merging {
//!                     *pending = 0;
//!                 }
//!             }
//!             Step::Write(EventsWrite::Pending(input)) => *pending = input.get(),
//!         }
//!     }
//! }
//!
//! let mut pending = u16::from_ne_bytes([1, 2]);
//! handle(&mut pending, Request::write(1, &[3])?);
//! assert_eq!(pending.to_ne_bytes(), [1, 3]);
//! let mut dst = [0; 2];
//! handle(&mut pending, Request::read(0, &mut dst)?);
//! assert_eq!(dst, [1, 3]);
//! assert_eq!(pending, 0);
//! # Ok::<_, boreah::RequestError>(())
//! ```
//!
//! For a write-one-to-clear mask, `#[reg(partial_write = "zero")]` skips
//! the initial read and zeroes all untouched bytes. The handler can then
//! apply `flags &= !input.get()` without clearing unrelated flags.
//!
//! [`RegisterValue`] provides typed `set` and `get`. Fixed-width integers
//! use native byte order and `[u8; N]` uses address order. Implement the
//! trait on a newtype for an explicit byte order. Manual fields also support
//! exact-width `put_bytes` and `copy_to` without a trait implementation.
//!
//! # Stored registers and notifications
//!
//! Use `#[reg_block(backed)]` to let Boreah access `Copy + RegisterValue`
//! fields on an instance. Here a read delivers the pending events before
//! the handler clears them. The period needs no match arm.
//!
//! ```
//! use boreah::{reg_block, Request, Step};
//!
//! #[reg_block(backed)]
//! #[repr(C)]
//! struct Timer {
//!     period: u32,
//!     #[reg(read_only, notify(read))]
//!     events: u32,
//! }
//!
//! let mut timer = Timer { period: 50, events: 3 };
//! let mut dst = [0; 8];
//! let mut cursor = Timer::access(Request::read(0usize, &mut dst)?);
//! while let Some(Step::Notify(TimerNotify::EventsRead)) = cursor.next_with(&mut timer) {
//!     timer.events = 0;
//! }
//! assert_eq!(&dst[..4], &50u32.to_ne_bytes());
//! assert_eq!(&dst[4..], &3u32.to_ne_bytes());
//! assert_eq!(timer.events, 0);
//! # Ok::<_, boreah::RequestError>(())
//! ```
//!
//! Each `next_with` call borrows the instance only for that call. Supply
//! the same logical instance each time. Changes made while handling a step
//! are visible to subsequent accesses. Notifications follow completed
//! guest accesses, including same-value stores. An internal RMW load,
//! ignored write or fixed-fill read generates no notification.
//!
//! If every field is automatic and there are no notifications or exposed
//! padding steps, the block implements [`Automatic`] and
//! `cursor.apply(&mut regs)` completes the in-block transfer.
//! Use `#[reg(manual)]` on individual fields that need validation or custom
//! side effects.
//!
//! # Indexed arrays and delegation
//!
//! A plain array is one register. `indexed` splits it into elements and
//! `region` gives the handler only the bytes touched. Combine them to
//! dispatch to repeated subdevices. Here a two-byte request straddles
//! two channels. Each child receives its own relative offset and shares
//! the original buffer and [`Coverage`].
//!
//! ```
//! use boreah::{reg_block, Coverage, Request, Step};
//!
//! #[reg_block(backed)]
//! #[repr(C)]
//! struct Channel { count: u16 }
//!
//! #[reg_block]
//! #[repr(C)]
//! struct Board {
//!     #[reg(indexed, region)]
//!     channels: [Channel; 2],
//! }
//!
//! let mut channels = [
//!     Channel { count: u16::from_ne_bytes([1, 2]) },
//!     Channel { count: u16::from_ne_bytes([3, 4]) },
//! ];
//! let mut dst = [0; 2];
//! let mut flags = [false; 2];
//! let mut coverage = Coverage::new(&mut flags);
//! let request = Request::read(1u16, &mut dst)?.track(&mut coverage)?;
//! let mut board = Board::access(request);
//! while let Some(step) = board.next() {
//!     match step {
//!         Step::Read(BoardRead::Channels(i, mut part)) => {
//!             Channel::access(part.request()).apply(&mut channels[i]);
//!         }
//!         Step::Write(BoardWrite::Channels(i, mut part)) => {
//!             Channel::access(part.request()).apply(&mut channels[i]);
//!         }
//!     }
//! }
//! assert!(coverage.all_handled());
//! assert_eq!(dst, [2, 3]);
//! # Ok::<_, boreah::RequestError>(())
//! ```
//!
//! For a memory window, use [`ReadRegion::range`] or [`WriteRegion::range`]
//! to index your storage directly. Region offsets are relative to the field or
//! indexed element. Padding offsets are relative to the block.
//!
//! # Attribute reference
//!
//! Apply `#[reg_block(...)]` to a nonempty, non-generic `#[repr(C)]` struct
//! with named, positive-sized members. Rust's `packed`, `packed(N)` and
//! `align(N)` modifiers determine actual placement. Use `#[cfg]` above
//! `#[reg_block]` to gate the whole declaration. Conditional fields are
//! unsupported. Combine field options inside `#[reg(...)]`. For example,
//! this register reports events on reads and accepts a write-one-to-clear
//! mask at the same address.
//!
//! ```
//! use boreah::{reg_block, Request, Step};
//!
//! #[reg_block(module = irq, read = Fetch, write = Store)]
//! #[repr(C)]
//! struct Interrupts {
//!     #[reg(name = Events, read_name = Status, write_name = Clear,
//!           partial_write = "zero")]
//!     pending: u16,
//! }
//!
//! # fn main() -> Result<(), boreah::RequestError> {
//! let mut flags = u16::MAX;
//! let mut cursor = irq::Block::access(Request::write(1usize, &[0x0f])?);
//! while let Some(step) = cursor.next() {
//!     match step {
//!         Step::Read(irq::Fetch::Status(out)) => out.set(flags),
//!         Step::Write(irq::Store::Clear(input)) => flags &= !input.get(),
//!     }
//! }
//! assert_eq!(flags.to_ne_bytes(), [0xff, 0xf0]);
//! assert_eq!(Interrupts::locate(1), Some(irq::Field::Events));
//! # Ok(())
//! # }
//! ```
//!
//! ## Block options
//!
//! | Option | Effect |
//! | --- | --- |
//! | `backed` | Store ordinary values automatically. The default is manual handling. Requires `layout = "keep"`. |
//! | `read_only`, `write_only`, `write_only(fill = 0xff)` | Set the default direction of non-padding fields. The default allows both directions. |
//! | `module = port` | Group generated types in `port`. With the default layout the original struct is also available as `port::Block`. |
//! | `layout = "keep"` | Keep the input struct and its visibility. This is the default. |
//! | `layout = "private"` | Replace the original public path with an opaque `port::Block` having the same size and alignment. The module defaults to the snake_case struct name. |
//! | `read`, `write`, `field`, `step`, `exposed_step`, `notify` | Override generated type names with identifiers, e.g. `read = Fetch`. Only backed blocks generate `notify`. |
//!
//! For `Port` the default sibling names are `PortRead`, `PortWrite`,
//! `PortField`, `PortStep`, `PortExposedStep` and, for backed mode,
//! `PortNotify`. Inside a module the `Port` prefix disappears. Module
//! placement requires a module-level declaration. Public manual whole-field
//! types must be visible to callers.
//!
//! The macro implements [`RegBlock`] for the layout, and `Port::access`
//! returns a [`Cursor<'_, Port>`](Cursor). The cursor, its loop and all byte
//! movement live in this crate. The generated code only decodes offsets and
//! selects each field's handling.
//!
//! ## Field options
//!
//! | Option | Effect |
//! | --- | --- |
//! | `indexed` | Handle each outer array element independently. The variant carries its zero-based `usize` index before the handle. |
//! | `region` | Delegate the exact intersection, with no whole-field merge or automatic storage. |
//! | `padding` | Treat the member as reserved space. Use alone. Adjacent explicit and alignment padding coalesce. |
//! | `read_only` | Ignore writes, including partial writes, without a device read. |
//! | `write_only` or `write_only(fill = 0xff)` | Fill reads automatically. Use the field's fill byte, then the block's fill byte, then zero. Partial whole-field writes zero-extend. |
//! | `read_write` | Enable both directions even on a restricted block. Each explicit field direction replaces the block default. |
//! | `partial_write = "rmw"` or `partial_write = "zero"` | Preserve or zero untouched bytes of a writable whole field or element. RMW requires both directions. |
//! | `manual` | On a backed block, handle a whole field yourself in both enabled directions. Regions are already manual. |
//! | `notify(read)`, `notify(write)`, `notify(read, write)` | Notify after each selected automatic access. Only enabled directions are valid. |
//! | `name = Interrupt` | Override the field identity and default access variant names. The default converts the member to UpperCamelCase. |
//! | `read_name = Status`, `write_name = Acknowledge` | Rename individual manual access variants. Both still identify the same field through `field()`. |
//!
//! `Port::FIELDS` lists non-padding fields in declaration order.
//! `Port::locate(offset)` returns a field identity or `None` for padding
//! and outside addresses. Each identity exposes `name()`, `offset()`,
//! `size()` and `range()` for the full declared member, including an
//! entire indexed array. These queries and the layout constants are usable
//! in const expressions.
//!
//! # Request boundaries and coverage
//!
//! [`Request::read`] and [`Request::write`] use a whole slice. Use
//! [`Request::read_len`] or [`Request::write_len`] for a prefix of a staging
//! buffer. The offset selects the [`AccessIndex`] type (`u8`, `u16`, `u32`,
//! `u64` or `usize`). Length and last addressed byte must fit. For custom
//! storage implement [`ByteBuffer`] and [`ByteSink`] or [`ByteSource`].
//!
//! Check `has_remainder()` before any steps if the bus requires containment.
//! Otherwise `into_remainder()` returns the suffix beyond the block even
//! when iteration stopped early. Any skipped in-block bytes stay behind.
//! Use [`Request::rebase`] to forward the suffix to the next mapping.
//!
//! ```
//! use boreah::{reg_block, Coverage, Request};
//!
//! #[reg_block(backed)]
//! #[repr(C)]
//! struct Page { bytes: [u8; 4] }
//!
//! let mut first = Page { bytes: *b"abcd" };
//! let mut second = Page { bytes: *b"efgh" };
//! let mut dst = [0; 3];
//! let mut flags = [false; 3];
//! let mut coverage = Coverage::new(&mut flags);
//! let request = Request::read(3usize, &mut dst)?.track(&mut coverage)?;
//! let mut cursor = Page::access(request);
//! cursor.apply(&mut first);
//! assert!(cursor.all_handled()); // Just the byte in the first page.
//! let rest = cursor.into_remainder().unwrap().rebase(Page::SIZE)?;
//! Page::access(rest).apply(&mut second);
//! assert!(coverage.all_handled()); // All three bytes.
//! assert_eq!(&dst, b"def");
//! # Ok::<_, boreah::RequestError>(())
//! ```
//!
//! [`Request::track`] clears one flag per request byte. Dropped handles
//! leave bytes unmarked. Consuming a write with `ignore()` acknowledges it.
//! Borrowing `bytes()` or `bytes_mut()` leaves coverage unchanged. Use
//! `mark_handled(range)` relative to the start of that borrowed span.
//! Without tracking, `all_handled()` always returns `true` on cursors and spans.
//!
//! # Padding and scratch storage
//!
//! By default padding reads return zero and padding writes are ignored.
//! Use `with_padding_fill(byte)` to change the fill value.
//! Use `expose_padding()` to handle padding yourself through [`Step::Padding`].
//! Both affect only padding not yet processed.
//!
//! `Port::SIZE` includes padding. `MAX_FIELD_SIZE` excludes padding and
//! counts arrays in full. `SCRATCH_SIZE` is the largest manual whole value,
//! counting a single element for indexed arrays. `access` stores scratch
//! inline. `Port::access_with_scratch(request, &mut scratch)` returns a
//! [`BorrowedCursor<'_, '_, Port>`](BorrowedCursor) that borrows a caller-owned
//! `[u8; Port::SCRATCH_SIZE]`. Automatic conversions can still use temporary
//! stack space proportional to the stored value.
//!
//! The macro finds the runtime through `Cargo.toml`, including a renamed
//! dependency. In a macro that produces a manual field type, pass the layout's
//! explicit name in place of `Self`. Ordinary array lengths can use `Self`.
#![no_std]
#![deny(missing_docs)]
#![forbid(unsafe_code)]

extern crate self as boreah;

use core::{convert::Infallible, fmt};

mod buffer;
mod cursor;
#[doc(hidden)]
pub mod engine;
mod handle;
mod value;

pub use boreah_macros::reg_block;
pub use buffer::{
    AccessIndex, ByteBuffer, ByteSink, ByteSource, Coverage, Io, Request, RequestError,
};
pub use cursor::{
    AutoPadding, Automatic, BorrowedCursor, Cursor, CursorStep, ExposedPadding, PaddingMode,
    RegBlock,
};
pub use handle::{ReadPadding, ReadRegion, ReadTarget, WritePadding, WriteRegion, WriteSource};
pub use value::{ByteArray, RegisterArray, RegisterValue};

/// One operation yielded by a cursor.
///
/// Manual blocks fix `N` to [`Infallible`] and backed blocks use their
/// generated notification enum. `P` is [`Infallible`] unless padding is
/// exposed, in which case it is [`Padding`]. A by-value `match` can omit
/// arms whose payload is uninhabited.
#[derive(Debug)]
#[must_use]
pub enum Step<R, W, N = Infallible, P = Infallible> {
    /// Supply a value for a guest read or the read phase of a partial write.
    Read(R),
    /// Consume or explicitly ignore the incoming write.
    Write(W),
    /// Observe a completed access to a stored value.
    Notify(N),
    /// Handle an exposed padding span.
    Padding(P),
}

/// One exposed padding span, yielded after calling `expose_padding()`.
#[must_use]
pub enum Padding<
    'a,
    I: AccessIndex = usize,
    D: ByteSink + ?Sized = [u8],
    S: ByteSource + ?Sized = [u8],
> {
    /// Supply bytes for exposed padding.
    Read(ReadPadding<'a, I, D>),
    /// Handle a write to exposed padding.
    Write(WritePadding<'a, I, S>),
}

// Deriving Debug here would incorrectly require Debug on both backings.
impl<I: AccessIndex, D: ByteSink + ?Sized, S: ByteSource + ?Sized> fmt::Debug
    for Padding<'_, I, D, S>
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read(p) => p.fmt(f),
            Self::Write(p) => p.fmt(f),
        }
    }
}

// Keep negative consumer tests alongside the positive integration tests.
#[cfg(doctest)]
#[doc = include_str!("../tests/compile_fail.md")]
mod compile_fail {}
