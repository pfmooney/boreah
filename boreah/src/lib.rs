//! Interpret byte transfers against a Rust C-layout register map.
//!
//! Define a block with [`reg_block`], construct a [`Request`], then drive
//! the resulting cursor to completion. Each step borrows the cursor until
//! its handle is consumed or dropped. Check for a remainder before taking
//! any steps if the bus requires a single mapping.
//!
//! ```
//! use boreah::{reg_block, Request, Step};
//!
//! #[reg_block]
//! #[repr(C)]
//! struct Port { control: u16, #[reg(read_only)] status: u16 }
//!
//! let mut control = u16::from_ne_bytes([1, 2]);
//! let mut cursor = Port::access(Request::write(1usize, &[3, 4])?);
//! assert!(!cursor.has_remainder());
//! while let Some(step) = cursor.next() {
//!     match step {
//!         Step::Read(PortRead::Control(out)) => out.set(control),
//!         Step::Read(PortRead::Status(out)) => out.set(0),
//!         Step::Write(PortWrite::Control(input)) => control = input.get(),
//!     }
//! }
//! assert_eq!(control.to_ne_bytes(), [1, 3]);
//! # Ok::<_, boreah::RequestError>(())
//! ```
//!
//! ## Choosing how to handle fields
//!
//! Whole fields support exact-width copies. Implement [`RegisterValue`] to
//! enable typed access. Partial writes ask for the current value first,
//! unless the field uses `#[reg(partial_write = "zero")]`. Skipping the
//! initial read also skips the write. A `read_only` field ignores writes.
//! A `write_only` field fills reads and zero-extends partial writes.
//!
//! Use `#[reg(indexed)]` to split an array into elements. A `#[reg(region)]`
//! field lends the exact intersection to the handler, which can delegate it
//! with [`ReadRegion::request`] or [`WriteRegion::request`]. Padding reads
//! return zero by default. Use `with_padding_fill` or `expose_padding`
//! before iteration to change this behavior.
//!
//! ## Stored registers
//!
//! With `#[reg_block(backed)]`, `next_with` takes a fresh borrow of the
//! register instance for each call. Notifications follow completed transfers.
//! A fully automatic cursor also offers `apply`.
//!
//! ```
//! use boreah::{reg_block, BackedStep, Request};
//! #[reg_block(backed)]
//! #[repr(C)]
//! struct Timer {
//!     period: u32,
//!     #[reg(read_only, notify(read))]
//!     events: u32,
//! }
//! let mut timer = Timer { period: 50, events: 3 };
//! let mut dst = [0; 8];
//! let mut cursor = Timer::access(Request::read(0usize, &mut dst)?);
//! while let Some(BackedStep::Notify(TimerNotify::EventsRead)) = cursor.next_with(&mut timer) {
//!     timer.events = 0;
//! }
//! assert_eq!(&dst[4..], &3u32.to_ne_bytes());
//! assert_eq!(timer.events, 0);
//! # Ok::<_, boreah::RequestError>(())
//! ```
//!
//! Both modes process automatic spans only as the cursor advances. Stopping
//! early leaves later bytes untouched. Attach [`Coverage`] with
//! [`Request::track`] to find skipped bytes. The cursor's `all_handled`
//! checks the in-block prefix. Forward any suffix with `into_remainder`
//! and [`Request::rebase`] before checking the entire request's coverage.
#![no_std]
#![forbid(unsafe_code)]

mod buffer;
#[doc(hidden)]
pub mod engine;
mod handle;
mod value;

pub use boreah_macros::reg_block;
pub use buffer::{
    AccessIndex, ByteBuffer, ByteSink, ByteSource, Coverage, Io, Request, RequestError,
};
pub use handle::*;
pub use value::{ByteArray, RegisterArray, RegisterValue};

/// A manual operation on a register or delegated region.
#[derive(Debug)]
#[must_use]
pub enum Step<R, W> {
    Read(R),
    Write(W),
}

/// A manual operation or notification of a completed stored access.
#[derive(Debug)]
#[must_use]
pub enum BackedStep<R, W, N> {
    Read(R),
    Write(W),
    Notify(N),
}

/// A manual operation, including padding spans.
#[must_use]
pub enum ExposedStep<
    'a,
    R,
    W,
    I: AccessIndex = usize,
    D: ByteSink + ?Sized = [u8],
    S: ByteSource + ?Sized = [u8],
> {
    Read(R),
    Write(W),
    ReadPadding(ReadPadding<'a, I, D>),
    WritePadding(WritePadding<'a, I, S>),
}

/// A manual operation, padding span or notification of a completed stored access.
#[must_use]
pub enum ExposedBackedStep<
    'a,
    R,
    W,
    N,
    I: AccessIndex = usize,
    D: ByteSink + ?Sized = [u8],
    S: ByteSource + ?Sized = [u8],
> {
    Read(R),
    Write(W),
    Notify(N),
    ReadPadding(ReadPadding<'a, I, D>),
    WritePadding(WritePadding<'a, I, S>),
}

use core::fmt;

// Deriving Debug here would incorrectly require Debug on both backings.
macro_rules! exposed_debug {
    ($name:ident $(, $notify:ident)?) => {
        impl<R: fmt::Debug, W: fmt::Debug, $($notify: fmt::Debug,)? I: AccessIndex, D: ByteSink + ?Sized, S: ByteSource + ?Sized>
            fmt::Debug for $name<'_, R, W, $($notify,)? I, D, S>
        {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                match self {
                    Self::Read(r) => f.debug_tuple("Read").field(r).finish(),
                    Self::Write(w) => f.debug_tuple("Write").field(w).finish(),
                    $(Self::Notify(n) => f.debug_tuple("Notify").field(n as &$notify).finish(),)?
                    Self::ReadPadding(p) => p.fmt(f),
                    Self::WritePadding(p) => p.fmt(f),
                }
            }
        }
    }
}
exposed_debug!(ExposedStep);
exposed_debug!(ExposedBackedStep, N);

// Keep negative consumer tests alongside the positive integration tests.
#[cfg(doctest)]
#[doc = include_str!("../tests/compile_fail.md")]
mod compile_fail {}
