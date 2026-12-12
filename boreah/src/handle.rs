use core::{fmt, marker::PhantomData, ops::Range};

use crate::buffer::{View, index};
use crate::value::check_width;
use crate::{AccessIndex, ByteArray, ByteSink, ByteSource, Io, RegisterValue, Request};

pub(crate) enum Target<'a, D: ?Sized> {
    Direct(View<'a, &'a mut D>),
    Partial(View<'a, &'a mut D>, &'a mut [u8], Range<usize>),
    Merge(&'a mut [u8], &'a mut bool),
}

/// Supply a complete field value to a guest read or a read-modify-write.
#[must_use]
pub struct ReadTarget<
    'a,
    T,
    D: ByteSink + ?Sized = [u8],
    I: AccessIndex = usize,
    S: ByteSource + ?Sized = [u8],
> {
    pub(crate) target: Target<'a, D>,
    pub(crate) marker: PhantomData<(T, I, *const S)>,
}

impl<T, D: ByteSink + ?Sized, I: AccessIndex, S: ByteSource + ?Sized> ReadTarget<'_, T, D, I, S> {
    pub fn width(&self) -> usize {
        size_of::<T>()
    }

    #[inline]
    pub fn set(self, value: T)
    where
        T: RegisterValue,
    {
        check_width::<T>();
        self.put_bytes(value.to_bytes().as_ref());
    }

    /// Panics unless the slice covers the full value.
    #[inline]
    pub fn put_bytes(self, bytes: &[u8]) {
        assert_eq!(bytes.len(), self.width());
        self.supply(|buf| buf.copy_from_slice(bytes), |dst| dst.put(bytes));
    }

    pub fn fill(self, byte: u8) {
        self.supply(|buf| buf.fill(byte), |dst| dst.fill(byte));
    }

    #[inline]
    fn supply(self, encode: impl FnOnce(&mut [u8]), direct: impl FnOnce(View<'_, &mut D>)) {
        match self.target {
            Target::Direct(dst) => direct(dst),
            Target::Partial(dst, scratch, within) => {
                encode(scratch);
                dst.put(&scratch[within]);
            }
            Target::Merge(scratch, ready) => {
                encode(scratch);
                *ready = true;
            }
        }
    }
}

pub(crate) enum Source<'a, S: ?Sized> {
    Direct(View<'a, &'a S>),
    Merged(&'a [u8], Option<&'a mut [bool]>),
}

/// Consume or acknowledge a complete field write.
#[must_use]
pub struct WriteSource<
    'a,
    T,
    S: ByteSource + ?Sized = [u8],
    I: AccessIndex = usize,
    D: ByteSink + ?Sized = [u8],
> {
    pub(crate) source: Source<'a, S>,
    pub(crate) marker: PhantomData<(T, I, *const D)>,
}
impl<T, S: ByteSource + ?Sized, I: AccessIndex, D: ByteSink + ?Sized> WriteSource<'_, T, S, I, D> {
    pub fn width(&self) -> usize {
        size_of::<T>()
    }

    #[inline]
    pub fn get(self) -> T
    where
        T: RegisterValue,
    {
        check_width::<T>();
        let mut bytes = T::Bytes::zeroed();
        self.copy_to(bytes.as_mut());
        T::from_bytes(bytes)
    }

    /// Panics unless the slice covers the full value.
    #[inline]
    pub fn copy_to(self, dst: &mut [u8]) {
        assert_eq!(dst.len(), self.width());
        match self.source {
            Source::Direct(src) => src.copy(dst),
            Source::Merged(bytes, flags) => {
                dst.copy_from_slice(bytes);
                if let Some(f) = flags {
                    f.fill(true);
                }
            }
        }
    }

    pub fn ignore(self) {
        match self.source {
            Source::Direct(src) => src.finish(),
            Source::Merged(_, Some(flags)) => flags.fill(true),
            Source::Merged(_, None) => {}
        }
    }
}

impl<T, D: ByteSink + ?Sized, I: AccessIndex, S: ByteSource + ?Sized> fmt::Debug
    for ReadTarget<'_, T, D, I, S>
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReadTarget")
            .field("width", &self.width())
            .finish()
    }
}
impl<T, D: ByteSink + ?Sized, I: AccessIndex, S: ByteSource + ?Sized> fmt::Debug
    for WriteSource<'_, T, S, I, D>
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WriteSource")
            .field("width", &self.width())
            .finish()
    }
}

// Regions and padding have the same transfer rules. Only regions can
// delegate a subrequest, so only they carry the opposite backing type.
macro_rules! span {
    ($name:ident, $offset:ident, $range:ident, $($param:ident: $bound:ident),+ ; $data:ty) => {
        #[must_use]
        pub struct $name<'a, I: AccessIndex = usize, $($param: $bound + ?Sized = [u8]),+> {
            pub(crate) offset: usize,
            pub(crate) view: View<'a, $data>,
            pub(crate) marker: PhantomData<(I, $(*const $param),+)>,
        }

        impl<'a, I: AccessIndex, $($param: $bound + ?Sized),+> $name<'a, I, $($param),+> {
            pub fn $offset(&self) -> I { index(self.offset) }
            pub fn len(&self) -> I { index(self.view.len) }
            pub fn is_empty(&self) -> bool { false }
            pub fn $range(&self) -> Range<usize> { self.offset..self.offset + self.view.len }
            pub fn all_handled(&self) -> bool { self.view.all_handled() }
            /// Acknowledge a range relative to this handle's byte slice.
            pub fn mark_handled(&mut self, range: Range<usize>) { self.view.mark(range); }
        }

        impl<I: AccessIndex, $($param: $bound + ?Sized),+> fmt::Debug for $name<'_, I, $($param),+> {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.debug_struct(stringify!($name))
                    .field(stringify!($offset), &self.offset)
                    .field("length", &self.view.len).finish()
            }
        }
    }
}
span!(ReadRegion, offset, range, D: ByteSink, S: ByteSource; &'a mut D);
span!(WriteRegion, offset, range, D: ByteSink, S: ByteSource; &'a S);
span!(ReadPadding, block_offset, block_range, D: ByteSink; &'a mut D);
span!(WritePadding, block_offset, block_range, S: ByteSource; &'a S);

macro_rules! region {
    ($name:ident, $io:ident) => {
        impl<I: AccessIndex, D: ByteSink + ?Sized, S: ByteSource + ?Sized> $name<'_, I, D, S> {
            pub fn offset_usize(&self) -> usize {
                self.offset
            }
            pub fn len_usize(&self) -> usize {
                self.view.len
            }
            /// Lend exactly this intersection to another block.
            pub fn request(&mut self) -> Request<'_, I, D, S> {
                Request {
                    offset: self.offset(),
                    view: self.view.sub(0..self.view.len, |data| Io::$io(*data)),
                }
            }
        }
    };
}
region!(ReadRegion, Read);
region!(WriteRegion, Write);

mod sealed {
    // The slice must use the same offsets and length as the logical buffer.
    pub trait Contiguous: AsRef<[u8]> + AsMut<[u8]> {}
    impl Contiguous for [u8] {}
    impl<const N: usize> Contiguous for [u8; N] {}
}

macro_rules! read_span {
    ($name:ident $(, $s:ident)?) => {
        impl<I: AccessIndex, D: ByteSink + ?Sized $(, $s: ByteSource + ?Sized)?> $name<'_, I, D $(, $s)?> {
            pub fn fill(self, byte: u8) { self.view.fill(byte); }
            pub fn put_bytes(self, src: &[u8]) { self.view.put(src); }
            /// Borrow from a byte slice or array without marking coverage.
            /// Call `mark_handled` after processing.
            pub fn bytes_mut(&mut self) -> &mut [u8] where D: sealed::Contiguous {
                &mut self.view.data.as_mut()[self.view.start..][..self.view.len]
            }
        }
    }
}
read_span!(ReadRegion, S);
read_span!(ReadPadding);

macro_rules! write_span {
    ($name:ident $(, $d:ident)?) => {
        impl<I: AccessIndex, $($d: ByteSink + ?Sized,)? S: ByteSource + ?Sized> $name<'_, I, $($d,)? S> {
            pub fn ignore(self) { self.view.finish(); }
            pub fn copy_to(self, dst: &mut [u8]) { self.view.copy(dst); }
            /// Borrow from a byte slice or array without marking coverage.
            /// Call `mark_handled` after processing.
            pub fn bytes(&self) -> &[u8] where S: sealed::Contiguous {
                &self.view.data.as_ref()[self.view.start..][..self.view.len]
            }
        }
    }
}
write_span!(WriteRegion, D);
write_span!(WritePadding);
