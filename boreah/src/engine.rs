// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Direction-specific request state used by generated dispatch.
use core::{
    marker::PhantomData,
    ops::{ControlFlow, Range},
};

use crate::buffer::{AccessIndex, ByteSink, ByteSource, Io, Request, View};
use crate::handle::{
    ReadPadding, ReadRegion, ReadTarget, Source, Target, WritePadding,
    WriteRegion, WriteSource,
};
use crate::value::{ByteArray, RegisterValue, check_width};
use crate::{CursorStep, Padding, RegBlock};

/// Layout-specific operations implemented by the macro for each block.
#[doc(hidden)]
pub trait Dispatch<Block: RegBlock> {
    fn part(pos: usize, remaining: usize) -> Option<Part<Block::Field>>;

    #[allow(clippy::type_complexity)]
    fn read<
        's,
        I: AccessIndex,
        D: ByteSink + ?Sized + 's,
        S: ByteSource + ?Sized + 's,
        B: AsMut<[u8]>,
    >(
        side: Reader<'s, Block::Field, I, D, S, B>,
        part: Part<Block::Field>,
        field: Block::Field,
        regs: &mut Block::Instance,
    ) -> ControlFlow<
        CursorStep<'s, Block, I, D, S>,
        Reader<'s, Block::Field, I, D, S, B>,
    >;

    #[allow(clippy::type_complexity)]
    fn write<
        's,
        I: AccessIndex,
        D: ByteSink + ?Sized + 's,
        S: ByteSource + ?Sized + 's,
        B: AsMut<[u8]>,
    >(
        side: Writer<'s, Block::Field, I, D, S, B>,
        part: Part<Block::Field>,
        field: Block::Field,
        regs: &mut Block::Instance,
    ) -> ControlFlow<
        CursorStep<'s, Block, I, D, S>,
        Writer<'s, Block::Field, I, D, S, B>,
    >;
}

/// The intersection with one field, array element or padding run.
#[derive(Clone, Copy, Debug)]
pub struct Part<F> {
    pub field: Option<F>,
    pub index: usize,
    offset: usize,
    len: usize,
    width: usize,
    merged: bool,
}

impl<F> Part<F> {
    pub const fn field(
        field: F,
        relative: usize,
        stride: usize,
        remaining: usize,
    ) -> Self {
        let offset = relative % stride;
        let available = stride - offset;
        Self {
            field: Some(field),
            index: relative / stride,
            offset,
            len: if remaining < available { remaining } else { available },
            width: stride,
            merged: false,
        }
    }

    pub const fn padding(
        pos: usize,
        boundary: usize,
        remaining: usize,
    ) -> Self {
        let available = boundary - pos;
        Self {
            field: None,
            index: 0,
            offset: pos,
            len: if remaining < available { remaining } else { available },
            width: 0,
            merged: false,
        }
    }

    fn is_full(&self) -> bool {
        self.len == self.width
    }

    fn within(&self) -> Range<usize> {
        self.offset..self.offset + self.len
    }
}

pub(crate) struct State<F, B> {
    scratch: B,
    base: usize,
    prefix: usize,
    consumed: usize,
    pending: Option<Part<F>>,
    ready: bool,
    padding_fill: u8,
}

impl<F: Copy, B> State<F, B> {
    // Check for exhaustion before entering the block-specific decoder.
    #[inline(always)]
    fn advance(
        &mut self,
        decode: impl FnOnce(usize, usize) -> Option<Part<F>>,
    ) -> Option<Part<F>> {
        if self.consumed == self.prefix {
            return None;
        }
        let part =
            decode(self.base + self.consumed, self.prefix - self.consumed)?;
        self.consumed += part.len;
        Some(part)
    }

    fn range(&self, part: Part<F>) -> Range<usize> {
        self.consumed - part.len..self.consumed
    }
}

pub(crate) struct Engine<
    'a,
    F,
    I: AccessIndex,
    D: ByteSink + ?Sized,
    S: ByteSource + ?Sized,
    B,
> {
    request: Request<'a, I, D, S>,
    state: State<F, B>,
}

pub(crate) enum Direction<R, W> {
    Read(R),
    Write(W),
}

impl<
    'a,
    F: Copy,
    I: AccessIndex,
    D: ByteSink + ?Sized,
    S: ByteSource + ?Sized,
    B: AsMut<[u8]>,
> Engine<'a, F, I, D, S, B>
{
    pub fn new(request: Request<'a, I, D, S>, size: usize, scratch: B) -> Self {
        let base = request.offset.try_into().unwrap_or(usize::MAX);
        let prefix = request.view.len.min(size.saturating_sub(base));
        Self {
            request,
            state: State {
                scratch,
                base,
                prefix,
                consumed: 0,
                pending: None,
                ready: false,
                padding_fill: 0,
            },
        }
    }

    pub fn set_padding_fill(&mut self, byte: u8) {
        self.state.padding_fill = byte;
    }

    pub fn has_remainder(&self) -> bool {
        self.state.prefix < self.request.view.len
    }

    pub fn into_remainder(self) -> Option<Request<'a, I, D, S>> {
        self.request.suffix(self.state.prefix)
    }

    pub fn all_handled(&self) -> bool {
        self.request
            .view
            .flags
            .as_deref()
            .is_none_or(|f| f[..self.state.prefix].iter().all(|b| *b))
    }

    // The only place the request direction is inspected.
    #[inline]
    pub fn direction(&mut self) -> Lent<'_, F, I, D, S, B> {
        let View { data, start, flags, .. } = &mut self.request.view;
        let flags = flags.as_deref_mut();
        let state = &mut self.state;
        match data {
            Io::Read(dst) => Direction::Read(Reader {
                dst: &mut **dst,
                start: *start,
                flags,
                state,
                marker: PhantomData,
            }),
            Io::Write(src) => Direction::Write(Writer {
                src: &**src,
                start: *start,
                flags,
                state,
                marker: PhantomData,
            }),
        }
    }
}

// Index and opposite backing types appear only in handle signatures.
type Marker<I, T> = PhantomData<(fn() -> I, fn() -> *const T)>;

pub(crate) type Lent<'s, F, I, D, S, B> =
    Direction<Reader<'s, F, I, D, S, B>, Writer<'s, F, I, D, S, B>>;

/// The in-block prefix of a guest read, lent for one cursor call.
pub struct Reader<'s, F, I, D: ?Sized, S: ?Sized, B> {
    dst: &'s mut D,
    start: usize,
    flags: Option<&'s mut [bool]>,
    state: &'s mut State<F, B>,
    marker: Marker<I, S>,
}

/// The in-block prefix of a guest write, lent for one cursor call.
pub struct Writer<'s, F, I, D: ?Sized, S: ?Sized, B> {
    src: &'s S,
    start: usize,
    flags: Option<&'s mut [bool]>,
    state: &'s mut State<F, B>,
    marker: Marker<I, D>,
}

// Short borrows serve automatic transfers. Consuming forms lend a handle
// for the rest of the step.
impl<
    's,
    F: Copy,
    I: AccessIndex,
    D: ByteSink + ?Sized,
    S: ByteSource + ?Sized,
    B: AsMut<[u8]>,
> Reader<'s, F, I, D, S, B>
{
    #[inline]
    pub fn advance(
        &mut self,
        decode: impl FnOnce(usize, usize) -> Option<Part<F>>,
    ) -> Option<Part<F>> {
        self.state.advance(decode)
    }

    fn view(&mut self, part: Part<F>) -> View<'_, &mut D> {
        let range = self.state.range(part);
        View {
            data: &mut *self.dst,
            start: self.start + range.start,
            len: range.len(),
            flags: self.flags.as_deref_mut().map(|f| &mut f[range]),
        }
    }

    fn into_view(
        self,
        part: Part<F>,
    ) -> (View<'s, &'s mut D>, &'s mut State<F, B>) {
        let range = self.state.range(part);
        let view = View {
            data: self.dst,
            start: self.start + range.start,
            len: range.len(),
            flags: self.flags.map(|f| &mut f[range]),
        };
        (view, self.state)
    }

    pub fn fill(&mut self, part: Part<F>, byte: u8) {
        self.view(part).fill(byte);
    }

    pub(crate) fn auto_padding(&mut self, part: Part<F>) {
        let byte = self.state.padding_fill;
        self.fill(part, byte);
    }

    #[inline]
    pub fn load<T: Copy + RegisterValue>(&mut self, part: Part<F>, value: T) {
        check_width::<T>();
        let bytes = value.to_bytes();
        let dst = self.view(part);
        if part.is_full() {
            dst.put(&bytes);
        } else {
            dst.put(&bytes.as_ref()[part.within()]);
        }
    }

    #[inline]
    pub fn target<T>(self, part: Part<F>) -> ReadTarget<'s, T, I, D, S> {
        let (dst, state) = self.into_view(part);
        let target = if part.is_full() {
            Target::Direct(dst)
        } else {
            Target::Partial(
                dst,
                &mut state.scratch.as_mut()[..part.width],
                part.within(),
            )
        };
        ReadTarget { target, marker: PhantomData }
    }

    pub fn region(self, part: Part<F>) -> ReadRegion<'s, I, D, S> {
        ReadRegion {
            offset: part.offset,
            view: self.into_view(part).0,
            marker: PhantomData,
        }
    }

    pub(crate) fn padding(self, part: Part<F>) -> Padding<'s, I, D, S> {
        Padding::Read(ReadPadding {
            offset: part.offset,
            view: self.into_view(part).0,
            marker: PhantomData,
        })
    }
}

impl<
    's,
    F: Copy,
    I: AccessIndex,
    D: ByteSink + ?Sized,
    S: ByteSource + ?Sized,
    B: AsMut<[u8]>,
> Writer<'s, F, I, D, S, B>
{
    #[inline]
    pub fn advance(
        &mut self,
        decode: impl FnOnce(usize, usize) -> Option<Part<F>>,
    ) -> Option<Part<F>> {
        // Finish a supplied RMW read before checking for exhaustion. The
        // read already reserved this part, even if it ended the request.
        if let Some(mut part) = self.state.pending.take()
            && self.state.ready
        {
            part.merged = true;
            return Some(part);
        }
        self.state.advance(decode)
    }

    fn view(&mut self, part: Part<F>) -> View<'_, &S> {
        let range = self.state.range(part);
        View {
            data: self.src,
            start: self.start + range.start,
            len: range.len(),
            flags: self.flags.as_deref_mut().map(|f| &mut f[range]),
        }
    }

    fn into_view(
        self,
        part: Part<F>,
    ) -> (View<'s, &'s S>, &'s mut State<F, B>) {
        let range = self.state.range(part);
        let view = View {
            data: self.src,
            start: self.start + range.start,
            len: range.len(),
            flags: self.flags.map(|f| &mut f[range]),
        };
        (view, self.state)
    }

    pub fn ignore(&mut self, part: Part<F>) {
        self.view(part).finish();
    }

    /// Whether an RMW write must first obtain the old value.
    pub fn read_phase(&self, part: Part<F>) -> bool {
        !part.merged && !part.is_full()
    }

    #[inline]
    pub fn merge<T>(self, part: Part<F>) -> ReadTarget<'s, T, I, D, S> {
        let State { scratch, pending, ready, .. } = self.state;
        *pending = Some(part);
        *ready = false;
        ReadTarget {
            target: Target::Merge(&mut scratch.as_mut()[..part.width], ready),
            marker: PhantomData,
        }
    }

    #[inline]
    pub fn input<T>(self, part: Part<F>) -> WriteSource<'s, T, I, D, S> {
        let (src, state) = self.into_view(part);
        let source = if part.is_full() {
            Source::Direct(src)
        } else {
            let buf = &mut state.scratch.as_mut()[..part.width];
            if !part.merged {
                buf.fill(0);
            }
            src.data.read_at(src.start, &mut buf[part.within()]);
            Source::Merged(buf, src.flags)
        };
        WriteSource { source, marker: PhantomData }
    }

    pub fn region(self, part: Part<F>) -> WriteRegion<'s, I, D, S> {
        WriteRegion {
            offset: part.offset,
            view: self.into_view(part).0,
            marker: PhantomData,
        }
    }

    pub(crate) fn auto_padding(&mut self, part: Part<F>) {
        self.ignore(part);
    }

    pub(crate) fn padding(self, part: Part<F>) -> Padding<'s, I, D, S> {
        Padding::Write(WritePadding {
            offset: part.offset,
            view: self.into_view(part).0,
            marker: PhantomData,
        })
    }

    /// Decode the stored value after this write and acknowledge the bytes.
    /// Fetch the old value by value only when needed, even for packed arrays.
    #[inline]
    pub fn store<T: Copy + RegisterValue>(
        &mut self,
        part: Part<F>,
        zero: bool,
        old: impl FnOnce() -> T,
    ) -> T {
        check_width::<T>();
        let mut bytes = if !zero && !part.is_full() {
            old().to_bytes()
        } else {
            T::Bytes::zeroed()
        };
        let src = self.view(part);
        if part.is_full() {
            src.data.read_at(src.start, bytes.as_mut());
        } else {
            src.data.read_at(src.start, &mut bytes.as_mut()[part.within()]);
        }
        src.finish();
        T::from_bytes(bytes)
    }
}
