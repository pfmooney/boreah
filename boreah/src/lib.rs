// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Boreah helps you emulate the registers of a virtual device.
//!
//! Emulating a write to a single, naturally aligned register is often
//! straightforward. What if the guest starts a write halfway through that
//! register and ends in a read-only neighbor? The device has to preserve
//! the untouched bytes, ignore the protected ones, and apply any side
//! effects in the right order. Repeating that logic for every device makes
//! handlers longer and mistakes harder to spot.
//!
//! Describe the register layout once and Boreah splits each bus
//! request at register boundaries, enforces access permissions, and handles
//! partial values. Your device code decides what each register means, where
//! state lives, and when to take locks or trigger side effects.
//!
//! Rust computes field offsets and sizes at compile time. The generated code
//! uses static dispatch and builds no register map at runtime. Boreah is
//! `no_std`, needs no allocator, and never casts guest bytes to a Rust struct.
//!
//! # How it works
//!
//! 1. Describe a **register block** with [`#[reg_block]`](reg_block) on a
//!    `#[repr(C)]` struct. The struct can serve purely as an address map.
//! 2. Pass a [`Request`] (a read or write, byte offset, and borrowed buffer)
//!    to the generated `Block::access` method.
//! 3. Drive the resulting [`Cursor`] in address order. It handles automatic
//!    accesses itself and yields a [`Step`] whenever it needs your code.
//!
//! Choose how to handle each field. You can mix all three in one block.
//!
//! | Handling | Device responsibility |
//! | --- | --- |
//! | Manual (default with `#[reg_block]`) | Supply a value on reads and interpret incoming writes. |
//! | Backed (default with `#[reg_block(backed)]`) | Provide an instance for automatic loads and stores, optionally with notifications. |
//! | Region | Process the requested bytes directly or forward them to a child device. |
//!
//! # Two registers from a virtio queue
//!
//! In the legacy virtio PCI header, the guest accesses the selected queue's
//! address as a 32-bit page frame number (PFN). The next register holds
//! the queue size. The device can keep a byte address in its own `Queue`
//! and convert to and from 4 KiB pages only when the guest accesses the PFN.
//!
//! Here we handle just those six bytes, using offsets relative to the
//! start of the pair. `packed` prevents trailing padding. This excerpt
//! assumes a little-endian host and an in-bounds request.
//!
//! ```
//! use boreah::{Request, Step, reg_block};
//!
//! #[reg_block]
//! #[repr(C, packed)]
//! struct QueueRegs {
//!     pfn: u32,
//!     #[reg(read_only)]
//!     size: u16,
//! }
//!
//! struct Queue { address: u64, size: u16 }
//!
//! impl Queue {
//!     fn access(&mut self, request: Request<'_>) {
//!         let mut cursor = QueueRegs::access(request);
//!         while let Some(step) = cursor.next() {
//!             match step {
//!                 Step::Read(QueueRegsRead::Pfn(out)) => {
//!                     out.set((self.address >> 12) as u32);
//!                 }
//!                 Step::Read(QueueRegsRead::Size(out)) => out.set(self.size),
//!                 Step::Write(QueueRegsWrite::Pfn(input)) => {
//!                     self.address = u64::from(input.get()) << 12;
//!                 }
//!             }
//!         }
//!     }
//! }
//! # assert_eq!(QueueRegs::SIZE, 6);
//! # let mut queue = Queue { address: 0x3000, size: 256 };
//! # queue.access(Request::write(3, &[0xaa, 0xbb])?);
//! # let mut expected = 3u32.to_ne_bytes();
//! # expected[3] = 0xaa;
//! # assert_eq!(queue.address, u64::from(u32::from_ne_bytes(expected)) << 12);
//! # let mut size = [0; 2];
//! # queue.access(Request::read(4, &mut size)?);
//! # assert_eq!(size, 256u16.to_ne_bytes());
//! # Ok::<_, boreah::RequestError>(())
//! ```
//!
//! On a read, `out.set(...)` supplies the register value. On a write,
//! `input.get()` returns the incoming value. The macro generates `QueueRegsRead`
//! and `QueueRegsWrite` with exactly the operations the handler can receive.
//! Rust checks that the match covers them all.
//!
//! ## A write across both registers
//!
//! Consider `Request::write(3, &[0xaa, 0xbb])`. The write touches the
//! last byte of `pfn` and the first byte of `size`. To preserve the other
//! three bytes of `pfn`, the cursor starts with a **read**.
//!
//! | Operation | Effect |
//! | --- | --- |
//! | `QueueRegsRead::Pfn` | The handler supplies the current page frame number. |
//! | `QueueRegsWrite::Pfn` | The handler receives a complete `u32` with byte 3 replaced by `0xaa`. |
//! | Write to `size` | Boreah ignores `0xbb`. There is no `QueueRegsWrite::Size` variant. |
//!
//! **Drive the cursor to `None`.** Here the last call to [`Cursor::next`]
//! ignores the write to `size` and, if you're tracking [`Coverage`], marks
//! that byte handled. Creating a cursor does no I/O. Stopping early leaves
//! later bytes untouched.
//!
//! The [runnable virtio example](#example-virtio) places both registers
//! in the full legacy header with MSI-X disabled. It combines manual queue
//! access with automatic storage and notifications.
//!
//! # Register access
//!
//! ## Permissions
//!
//! By default, registers allow both reads and writes. Set `read_only` or
//! `write_only` on the block or on individual fields. A field's permissions
//! override the block default. These rules also apply to regions.
//!
//! Boreah ignores writes to read-only fields. The [device example](#example-device)
//! shows how this protects a status register when a write crosses into it.
//! Reads of write-only fields use the field's fill byte, then the block's
//! fill byte, then zero.
//!
//! ## Partial accesses
//!
//! Manual whole-field handlers always work with a complete value. On reads
//! Boreah copies only the requested bytes to the guest. Full writes supply
//! the incoming value directly. For partial writes the register's semantics
//! determine which policy to use.
//!
//! - **Read-modify-write** (`"rmw"`, the read-write default) preserves the
//!   other bytes as in the [queue example](#a-write-across-both-registers).
//!   Use [`ReadTarget::is_rmw`] to suppress guest read side effects during
//!   the merge. Dropping the read handle without supplying a value also
//!   skips the dependent write.
//! - **Zero extension** (`"zero"`, required for write-only whole fields)
//!   supplies zeros outside the request and skips the initial read. For a
//!   write-one-to-clear register, declare `#[reg(partial_write = "zero")]`
//!   and apply `flags &= !input.get()`. Only bits written as ones clear.
//!   See the example on [`WriteSource`].
//!
//! ## Fallback handling
//!
//! A device with several queues can expose them all through the same
//! pair of registers. The guest writes a queue index to a separate selector
//! register. What happens if that index is out of range?
//!
//! Match the step together with the result of the queue lookup. Two `None`
//! arms handle every register when the queue is missing. Rust still checks
//! that the `Some` arms cover every operation on a valid queue.
//!
//! ```
//! # use boreah::{Coverage, Request, Step, reg_block};
//! # #[reg_block]
//! # #[repr(C, packed)]
//! # struct QueueRegs { pfn: u32, #[reg(read_only)] size: u16 }
//! # struct Queue { address: u64, size: u16 }
//! # let mut queues = [Queue { address: 0, size: 256 }];
//! # let mut flags = [false; 1];
//! # let mut coverage = Coverage::new(&mut flags);
//! # let request = Request::write(1usize, &[0xaa])?.track(&mut coverage)?;
//! # let mut cursor = QueueRegs::access(request);
//! let index = 99; // The guest selected a queue that does not exist.
//! # while let Some(step) = cursor.next() {
//! let selected = queues.get_mut(index);
//! match (step, selected) {
//!     (Step::Read(read), None) => read.fill(0),
//!     (Step::Write(write), None) => write.ignore(),
//!     (Step::Read(QueueRegsRead::Size(out)), Some(q)) => out.set(q.size),
//!     (Step::Read(QueueRegsRead::Pfn(out)), Some(q)) => {
//!         out.set((q.address >> 12) as u32);
//!     }
//!     (Step::Write(QueueRegsWrite::Pfn(input)), Some(q)) => {
//!         q.address = u64::from(input.get()) << 12;
//!     }
//! }
//! # }
//! # assert!(coverage.all_handled());
//! # Ok::<_, boreah::RequestError>(())
//! ```
//!
//! During a partial write, `fill(0)` supplies the old value for the merge.
//! The subsequent `ignore()` marks the write handled for [`Coverage`].
//! Match operations independent of the selector with `_` in the second
//! position, as the [virtio example](#example-virtio) does for notifications.
//!
//! ## Backed fields and notifications
//!
//! With `#[reg_block(backed)]`, Boreah loads and stores `Copy + RegisterValue`
//! fields on an instance. A backed block with no manual fields, regions,
//! or notifications implements [`Automatic`]. Unless you expose padding,
//! [`Cursor::apply`] then completes the in-block transfer in one call.
//!
//! You can customize individual fields in two ways.
//!
//! - Use `#[reg(manual)]` when the device must decide whether to accept a
//!   write or compute a value before a read.
//! - Use `#[reg(notify(read))]` or `#[reg(notify(write))]` to react **after**
//!   a transfer. The [timer example](#example-timer) uses a read notification
//!   to clear an event register.
//!
//! In either case, loop over [`Cursor::next_with`] with the same instance.
//! You can update the instance while handling a step. Later accesses see
//! those changes. See [`Step::Notify`] for notification timing and variant names.
//!
//! ## Arrays and regions
//!
//! A plain array is one register. With `#[reg(indexed)]` each element is
//! independent and the variant carries its `usize` index before the handle.
//!
//! Use `#[reg(region)]` for a memory window or child device. [`ReadRegion`]
//! and [`WriteRegion`] expose only the bytes touched, without a whole-value
//! merge. Use `range()` to index storage or `request()` to lend the bytes
//! to another block. The [channels example](#example-channels) combines
//! both options with `#[reg(indexed, region)]`. A request spanning two
//! channels yields two handles, each with an offset relative to its channel.
//!
//! ## Padding
//!
//! By default, padding reads return zero and writes are ignored. Use
//! [`Cursor::with_padding_fill`] to change that byte or [`Cursor::expose_padding`]
//! to receive [`Step::Padding`] with block-relative offsets. Both affect only
//! padding the cursor has yet to process.
//!
//! # Request handling
//!
//! ## Boundaries and coverage
//!
//! [`Request`] validates the offset and length independently of the block.
//! If your bus requires containment, check [`Cursor::has_remainder`] before
//! driving the cursor. To split a transfer across mappings, forward the suffix
//! with [`Cursor::into_remainder`] and [`Request::rebase`]. See [`Coverage`]
//! for an example tracking which bytes each mapping handled.
//!
//! ## Byte order
//!
//! [`RegisterValue`] provides typed [`ReadTarget::set`] and [`WriteSource::get`].
//! Fixed-width integers use native byte order. Use `[u8; N]` for address-order
//! bytes or implement the trait on a newtype for an explicit byte order.
//! Manual fields can also use [`ReadTarget::put_bytes`] and [`WriteSource::copy_to`]
//! without implementing the trait.
//!
//! ## Scratch storage
//!
//! `QueueRegs::access` keeps scratch storage inside the cursor. If that
//! would take too much stack space, supply your own array with
//! [`QueueRegs::access_with_scratch`](RegBlock::access_with_scratch).
//! Neither constructor requires importing [`RegBlock`].
//!
//! # Attribute reference
//!
//! Apply `#[reg_block(...)]` to a nonempty, non-generic `#[repr(C)]` struct
//! with named, positive-sized members. Rust's `packed`, `packed(N)` and
//! `align(N)` modifiers affect placement. To conditionally compile a block,
//! put `#[cfg]` above `#[reg_block]`. Conditional fields are unsupported.
//!
//! ## Block attributes
//!
//! | Option | Effect |
//! | --- | --- |
//! | `backed` | [Store ordinary fields automatically](#backed-fields-and-notifications). Requires `layout = "keep"`. |
//! | `read_only`, `write_only`, `write_only(fill = 0xff)` | Set default [permissions](#permissions) for non-padding fields. Both directions are enabled by default. |
//! | `module = queue_regs` | Group [generated items](#generated-api) in a module. Requires a module-level declaration. |
//! | `layout = "keep"` (default) | Keep the input struct and its visibility. With a module, also expose it as `queue_regs::Block`. |
//! | `layout = "private"` | Expose only an opaque `queue_regs::Block` with the original size and alignment. The module defaults to the snake_case struct name. |
//! | `read`, `write`, `field`, `step`, `exposed_step`, `notify` | Override generated type names, e.g. `read = Fetch`. Only backed blocks support `notify`. |
//!
//! ## Field attributes
//!
//! Combine options in one attribute, e.g. `#[reg(read_only, notify(read))]`
//! on a stored field. You don't need to import `reg` separately.
//!
//! | Option | Effect |
//! | --- | --- |
//! | `read_only` | Ignore writes without reading the device. |
//! | `write_only`, `write_only(fill = 0xff)` | Return a fixed byte on reads. Zero-extend partial writes to whole values. |
//! | `read_write` | Enable both directions even on a restricted block. |
//! | `partial_write = "rmw"` or `"zero"` | [Preserve or zero untouched bytes](#partial-accesses) of a writable whole field or element. Defaults to `"rmw"` for read-write fields and `"zero"` for write-only fields. |
//! | `manual` | Handle a whole field on a backed block yourself in both enabled directions. |
//! | `notify(read)`, `notify(write)`, `notify(read, write)` | Request [notifications](#backed-fields-and-notifications) for selected automatic accesses. Only enabled directions are valid. |
//! | `indexed` | Handle each outer [array element](#arrays-and-regions) independently. |
//! | `region` | Delegate only the [requested bytes](#arrays-and-regions). Regions are always manual. |
//! | `padding` | Reserve space. Use alone. Adjacent explicit and alignment [padding](#padding) coalesce. |
//! | `name = Interrupt` | Override the field identity and default variant names. The default converts the member name to UpperCamelCase. |
//! | `read_name = Status`, `write_name = Acknowledge` | Rename individual manual access variants. Both still report the same identity through `field()`. |
//!
//! ## Generated API
//!
//! For `QueueRegs` the macro implements [`RegBlock`] and generates the following
//! items alongside the struct. Inside a generated module, type names lose the
//! `QueueRegs` prefix. Manual whole-field types must be as visible as their
//! access enums.
//!
//! | Item | Purpose |
//! | --- | --- |
//! | `QueueRegs::access(request)` | Create a [`Cursor`] with inline [scratch storage](#scratch-storage). |
//! | `QueueRegs::access_with_scratch(request, &mut scratch)` | Create a [`BorrowedCursor`] using a caller-supplied scratch array. |
//! | `QueueRegs::SCRATCH_SIZE` | Number of bytes required for [scratch storage](#scratch-storage). |
//! | `QueueRegsRead`, `QueueRegsWrite` | Manual operations. Use `field()` and `index()` to identify the register and optional element. |
//! | `QueueRegsRead::fill(byte)` | [Supply a repeated byte](#fallback-handling) for any whole value or requested region. |
//! | `QueueRegsWrite::ignore()` | [Acknowledge a write](#fallback-handling) to any field or region without applying it. |
//! | `QueueRegsNotify` (backed only) | Completed automatic accesses, with the same identity queries. |
//! | `QueueRegsStep`, `QueueRegsExposedStep` | [`Step`] aliases for default and exposed padding. |
//! | `QueueRegsField` | Field identity with `name()`, `offset()`, `size()` and `range()` for the full member, including an entire array. |
//! | `QueueRegs::FIELDS`, `QueueRegs::locate(offset)` | Non-padding fields in declaration order and lookup by byte offset. Padding and outside addresses return `None`. |
//! | `QueueRegs::SIZE`, `QueueRegs::HAS_PADDING`, `QueueRegs::MAX_FIELD_SIZE` | Total size including padding, whether padding exists, and largest non-padding field in bytes. |
//!
//! Layout queries are usable in const expressions.
//!
//! With `layout = "private"`, the macro derives the module name `queue_regs`
//! from `QueueRegs`. Declare the block at module scope.
//!
//! ```
//! #[boreah::reg_block(layout = "private")]
//! #[repr(C, packed)]
//! struct QueueRegs {
//!     pfn: u32,
//!     #[reg(read_only)]
//!     size: u16,
//! }
//!
//! # fn main() {
//! assert_eq!(queue_regs::Block::locate(4), Some(queue_regs::Field::Size));
//! # }
//! ```
//!
//! The macro finds the runtime through `Cargo.toml` even if you rename
//! the dependency. If another macro produces a manual field type, pass
//! the layout's explicit name in place of `Self`. Ordinary array lengths
//! can use `Self`.
//!
//! # Runnable examples
//!
//! Expand an example to see its complete source from `boreah/examples/`.
//! Run it from the workspace with `cargo run -p boreah --example timer`,
//! substituting the example name.
//!
//! <details id="example-device">
//! <summary><code>device</code> — A partial write crossing into a read-only register</summary>
//!
//! ```rust
#![doc = include_str!("../examples/device.rs")]
//! ```
//!
//! </details>
//!
//! <details id="example-virtio">
//! <summary><code>virtio</code> — Legacy PCI header, queue selection and interrupt acknowledgment</summary>
//!
//! ```rust
#![doc = include_str!("../examples/virtio.rs")]
//! ```
//!
//! </details>
//!
//! <details id="example-timer">
//! <summary><code>timer</code> — Automatic storage and clear-on-read events</summary>
//!
//! ```rust
#![doc = include_str!("../examples/timer.rs")]
//! ```
//!
//! </details>
//!
//! <details id="example-channels">
//! <summary><code>channels</code> — Delegating a transfer across two child devices</summary>
//!
//! ```rust
#![doc = include_str!("../examples/channels.rs")]
//! ```
//!
//! </details>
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
    AccessIndex, ByteBuffer, ByteSink, ByteSource, Coverage, Io, Request,
    RequestError,
};
pub use cursor::{
    AutoPadding, Automatic, BorrowedCursor, Cursor, CursorStep, ExposedPadding,
    PaddingMode, RegBlock,
};
pub use handle::{
    ReadPadding, ReadRegion, ReadTarget, WritePadding, WriteRegion, WriteSource,
};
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
    ///
    /// The generated notification enum appends `Read` or `Written` to
    /// the field identity, e.g. `EventsRead` or `PeriodWritten`. Indexed
    /// fields carry the element index and notify once per touched element.
    /// Partial accesses and same-value stores count. Internal reads for
    /// merging, ignored writes and fixed-fill reads do not notify.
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
