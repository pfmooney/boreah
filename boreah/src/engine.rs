//! Shared implementation used by generated cursors.
use core::{marker::PhantomData, ops::Range};

use crate::buffer::View;
use crate::handle::{Source, Target};
use crate::value::check_width;
use crate::*;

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
    pub const fn field(field: F, relative: usize, stride: usize, remaining: usize) -> Self {
        let offset = relative % stride;
        let available = stride - offset;
        Self {
            field: Some(field),
            index: relative / stride,
            offset,
            len: if remaining < available {
                remaining
            } else {
                available
            },
            width: stride,
            merged: false,
        }
    }

    pub const fn padding(pos: usize, boundary: usize, remaining: usize) -> Self {
        let available = boundary - pos;
        Self {
            field: None,
            index: 0,
            offset: pos,
            len: if remaining < available {
                remaining
            } else {
                available
            },
            width: 0,
            merged: false,
        }
    }

    fn within(&self) -> Range<usize> {
        self.offset..self.offset + self.len
    }
}

pub struct Engine<'a, F, I: AccessIndex, D: ByteSink + ?Sized, S: ByteSource + ?Sized, B> {
    request: Request<'a, I, D, S>,
    scratch: B,
    base: usize,
    prefix: usize,
    consumed: usize,
    pending: Option<Part<F>>,
    ready: bool,
    started: bool,
    padding_fill: u8,
}

impl<'a, F: Copy, I: AccessIndex, D: ByteSink + ?Sized, S: ByteSource + ?Sized, B: AsMut<[u8]>>
    Engine<'a, F, I, D, S, B>
{
    pub fn new(request: Request<'a, I, D, S>, size: usize, scratch: B) -> Self {
        let base = request.offset.try_into().unwrap_or(usize::MAX);
        let prefix = request.view.len.min(size.saturating_sub(base));
        Self {
            request,
            scratch,
            base,
            prefix,
            consumed: 0,
            pending: None,
            ready: false,
            started: false,
            padding_fill: 0,
        }
    }

    pub fn configure(&mut self, byte: u8) {
        debug_assert!(!self.started);
        self.padding_fill = byte;
    }

    pub fn has_remainder(&self) -> bool {
        self.prefix < self.request.view.len
    }

    pub fn into_remainder(self) -> Option<Request<'a, I, D, S>> {
        self.request.suffix(self.prefix)
    }

    pub fn all_handled(&self) -> bool {
        self.request
            .view
            .flags
            .as_deref()
            .is_none_or(|f| f[..self.prefix].iter().all(|b| *b))
    }

    // Reserve each intersection once. A supplied RMW read reuses the same
    // part and buffer coordinates on the next call, without another lookup.
    #[inline]
    pub fn advance(
        &mut self,
        decode: impl FnOnce(usize, usize) -> Option<Part<F>>,
    ) -> Option<Part<F>> {
        self.started = true;
        if let Some(mut part) = self.pending.take()
            && self.ready
        {
            part.merged = true;
            return Some(part);
        }
        let part = decode(self.base + self.consumed, self.prefix - self.consumed)?;
        self.consumed += part.len;
        Some(part)
    }

    pub fn is_read(&self) -> bool {
        matches!(self.request.view.data, Io::Read(_))
    }

    #[inline]
    pub fn read_phase(&self, part: Part<F>, zero: bool) -> bool {
        self.is_read() || (!zero && !part.merged && part.len < part.width)
    }

    fn range(&self, part: Part<F>) -> Range<usize> {
        self.consumed - part.len..self.consumed
    }

    fn destination(&mut self, part: Part<F>) -> View<'_, &mut D> {
        self.request.view.sub(self.range(part), |io| match io {
            Io::Read(dst) => &mut **dst,
            Io::Write(_) => unreachable!(),
        })
    }

    fn source(&mut self, part: Part<F>) -> View<'_, &S> {
        self.request.view.sub(self.range(part), |io| match io {
            Io::Write(src) => *src,
            Io::Read(_) => unreachable!(),
        })
    }

    pub fn acknowledge(&mut self, part: Part<F>) {
        self.request.view.mark(self.range(part));
    }

    pub fn fill(&mut self, part: Part<F>, byte: u8) {
        self.destination(part).fill(byte);
    }

    pub fn padding(&mut self, part: Part<F>) {
        if self.is_read() {
            self.fill(part, self.padding_fill);
        } else {
            self.acknowledge(part);
        }
    }

    pub fn read_padding(&mut self, part: Part<F>) -> ReadPadding<'_, I, D> {
        ReadPadding {
            offset: part.offset,
            view: self.destination(part),
            marker: PhantomData,
        }
    }
    pub fn write_padding(&mut self, part: Part<F>) -> WritePadding<'_, I, S> {
        WritePadding {
            offset: part.offset,
            view: self.source(part),
            marker: PhantomData,
        }
    }
    pub fn read_region(&mut self, part: Part<F>) -> ReadRegion<'_, I, D, S> {
        ReadRegion {
            offset: part.offset,
            view: self.destination(part),
            marker: PhantomData,
        }
    }
    pub fn write_region(&mut self, part: Part<F>) -> WriteRegion<'_, I, D, S> {
        WriteRegion {
            offset: part.offset,
            view: self.source(part),
            marker: PhantomData,
        }
    }

    #[inline]
    pub fn target<T>(&mut self, part: Part<F>) -> ReadTarget<'_, T, D, I, S> {
        let range = self.range(part);
        let target = if self.is_read() {
            let dst = self.request.view.sub(range, |io| match io {
                Io::Read(dst) => &mut **dst,
                Io::Write(_) => unreachable!(),
            });
            if part.len == part.width {
                Target::Direct(dst)
            } else {
                Target::Partial(dst, &mut self.scratch.as_mut()[..part.width], part.within())
            }
        } else {
            self.pending = Some(part);
            self.ready = false;
            Target::Merge(&mut self.scratch.as_mut()[..part.width], &mut self.ready)
        };
        ReadTarget {
            target,
            marker: PhantomData,
        }
    }

    #[inline]
    pub fn input<T>(&mut self, part: Part<F>) -> WriteSource<'_, T, S, I, D> {
        let range = self.range(part);
        let src = self.request.view.sub(range, |io| match io {
            Io::Write(src) => *src,
            Io::Read(_) => unreachable!(),
        });
        let source = if part.len == part.width {
            Source::Direct(src)
        } else {
            let buf = &mut self.scratch.as_mut()[..part.width];
            if !part.merged {
                buf.fill(0);
            }
            src.data.read_at(src.start, &mut buf[part.within()]);
            Source::Merged(buf, src.flags)
        };
        WriteSource {
            source,
            marker: PhantomData,
        }
    }

    #[inline]
    pub fn load<T: Copy + RegisterValue>(&mut self, part: Part<F>, value: T) {
        check_width::<T>();
        self.destination(part)
            .put(&value.to_bytes().as_ref()[part.within()]);
    }

    // The generated assignment and acknowledgment follow this conversion.
    // Fetch the old value by value only when needed, even for packed arrays.
    #[inline]
    pub fn store<T: Copy + RegisterValue>(
        &mut self,
        part: Part<F>,
        zero: bool,
        old: impl FnOnce() -> T,
    ) -> T {
        check_width::<T>();
        let mut bytes = if !zero && part.len < part.width {
            old().to_bytes()
        } else {
            T::Bytes::zeroed()
        };
        let src = self.source(part);
        src.data
            .read_at(src.start, &mut bytes.as_mut()[part.within()]);
        T::from_bytes(bytes)
    }
}
