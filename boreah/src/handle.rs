// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use core::{fmt, marker::PhantomData, ops::Range};

use crate::buffer::{View, index};
use crate::value::check_width;
use crate::{
    AccessIndex, ByteArray, ByteSink, ByteSource, Io, RegisterValue, Request,
};

type In<T> = fn(T);
type Out<T> = fn() -> T;

// A handler can shorten a borrowed backing's lifetime to the step lifetime.
// The return position keeps T covariant, and *const accepts unsized backings.
// Only the function signature appears in PhantomData. The actual storage
// borrow determines Send and Sync. No function or pointer is stored.
type Peer<T> = fn() -> *const T;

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
    I: AccessIndex = usize,
    D: ByteSink + ?Sized = [u8],
    S: ByteSource + ?Sized = [u8],
> {
    pub(crate) target: Target<'a, D>,
    pub(crate) marker: PhantomData<(In<T>, I, Peer<S>)>,
}

impl<T, I: AccessIndex, D: ByteSink + ?Sized, S: ByteSource + ?Sized>
    ReadTarget<'_, T, I, D, S>
{
    /// Declared width of the field value in bytes.
    pub fn width(&self) -> usize {
        size_of::<T>()
    }

    /// Returns `true` when a partial write needs the current value for merging.
    ///
    /// Supply the old value as usual, but skip side effects specific to guest
    /// reads, such as clearing a pending interrupt. Dropping this target
    /// without supplying a value also skips the dependent write.
    ///
    /// ```
    /// use boreah::ReadTarget;
    ///
    /// fn read_pending(pending: &mut u16, out: ReadTarget<'_, u16>) {
    ///     let merging = out.is_rmw();
    ///     out.set(*pending);
    ///     if !merging {
    ///         *pending = 0;
    ///     }
    /// }
    /// # use boreah::{reg_block, Request, Step};
    /// # #[reg_block]
    /// # #[repr(C)]
    /// # struct Events { pending: u16 }
    /// # let mut pending = u16::from_ne_bytes([1, 2]);
    /// # let mut dst = [0; 2];
    /// # for request in [Request::write(1usize, &[3])?, Request::read(0, &mut dst)?] {
    /// #     let mut cursor = Events::access(request);
    /// #     while let Some(step) = cursor.next() {
    /// #         match step {
    /// #             Step::Read(EventsRead::Pending(out)) => read_pending(&mut pending, out),
    /// #             Step::Write(EventsWrite::Pending(input)) => {
    /// #                 assert_eq!(pending.to_ne_bytes(), [1, 2]);
    /// #                 pending = input.get();
    /// #             }
    /// #         }
    /// #     }
    /// # }
    /// # assert_eq!(dst, [1, 3]);
    /// # assert_eq!(pending, 0);
    /// # Ok::<_, boreah::RequestError>(())
    /// ```
    pub fn is_rmw(&self) -> bool {
        matches!(self.target, Target::Merge(..))
    }

    /// Encode and supply `value` for the full field.
    #[inline]
    pub fn set(self, value: T)
    where
        T: RegisterValue,
    {
        check_width::<T>();
        self.put_bytes(value.to_bytes().as_ref());
    }

    /// Supply raw address-order bytes for the full field.
    ///
    /// Panics unless `bytes.len() == self.width()`.
    #[inline]
    pub fn put_bytes(self, bytes: &[u8]) {
        assert_eq!(bytes.len(), self.width());
        self.supply(|buf| buf.copy_from_slice(bytes), |dst| dst.put(bytes));
    }

    /// Supply a repeated `byte` across the entire field.
    pub fn fill(self, byte: u8) {
        self.supply(|buf| buf.fill(byte), |dst| dst.fill(byte));
    }

    #[inline]
    fn supply(
        self,
        encode: impl FnOnce(&mut [u8]),
        direct: impl FnOnce(View<'_, &mut D>),
    ) {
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
    // `bytes` holds the full field width (`part.width`), whereas `flags` covers
    // only the guest-requested intersection (`part.len`), so this is not a `View`.
    Merged(&'a [u8], Option<&'a mut [bool]>),
}

/// Consume or acknowledge a complete field write.
///
/// For a partial write to a read-write field, [`Self::get`] normally returns
/// the incoming bytes merged with the old value. For a write-one-to-clear
/// mask, use `partial_write = "zero"` so bits outside the request stay
/// clear in the mask. The same register can report status on reads.
///
/// ```
/// use boreah::{Request, Step, reg_block};
///
/// #[reg_block]
/// #[repr(C)]
/// struct Interrupts {
///     #[reg(partial_write = "zero", read_name = Status, write_name = Clear)]
///     pending: u16,
/// }
///
/// let mut flags = u16::MAX;
/// let mut cursor = Interrupts::access(Request::write(1usize, &[0x0f])?);
/// while let Some(step) = cursor.next() {
///     match step {
///         Step::Read(InterruptsRead::Status(out)) => out.set(flags),
///         Step::Write(InterruptsWrite::Clear(input)) => flags &= !input.get(),
///     }
/// }
/// assert_eq!(flags.to_ne_bytes(), [0xff, 0xf0]);
/// # Ok::<_, boreah::RequestError>(())
/// ```
#[must_use]
pub struct WriteSource<
    'a,
    T,
    I: AccessIndex = usize,
    D: ByteSink + ?Sized = [u8],
    S: ByteSource + ?Sized = [u8],
> {
    pub(crate) source: Source<'a, S>,
    pub(crate) marker: PhantomData<(Out<T>, I, Peer<D>)>,
}
impl<T, I: AccessIndex, D: ByteSink + ?Sized, S: ByteSource + ?Sized>
    WriteSource<'_, T, I, D, S>
{
    /// Declared width of the field value in bytes.
    pub fn width(&self) -> usize {
        size_of::<T>()
    }

    /// Decode and consume the full field value.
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

    /// Copy the full field's address-order bytes into `dst`.
    ///
    /// Panics unless `dst.len() == self.width()`.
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

    /// Discard the write while marking the requested bytes handled.
    pub fn ignore(self) {
        match self.source {
            Source::Direct(src) => src.finish(),
            Source::Merged(_, Some(flags)) => flags.fill(true),
            Source::Merged(_, None) => {}
        }
    }
}

impl<T, I: AccessIndex, D: ByteSink + ?Sized, S: ByteSource + ?Sized> fmt::Debug
    for ReadTarget<'_, T, I, D, S>
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReadTarget").field("width", &self.width()).finish()
    }
}
impl<T, I: AccessIndex, D: ByteSink + ?Sized, S: ByteSource + ?Sized> fmt::Debug
    for WriteSource<'_, T, I, D, S>
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WriteSource").field("width", &self.width()).finish()
    }
}

// Regions and padding have the same transfer rules. Only regions can
// delegate a subrequest, so only they carry the opposite backing type.
macro_rules! span {
    ($(#[$doc:meta])* $name:ident, $offset:ident, $range:ident, $($param:ident: $bound:ident),+ ; $data:ty) => {
        $(#[$doc])*
        #[must_use]
        pub struct $name<'a, I: AccessIndex = usize, $($param: $bound + ?Sized = [u8]),+> {
            pub(crate) offset: usize,
            pub(crate) view: View<'a, $data>,
            pub(crate) marker: PhantomData<(I, $(Peer<$param>),+)>,
        }

        impl<'a, I: AccessIndex, $($param: $bound + ?Sized),+> $name<'a, I, $($param),+> {
            /// Starting byte offset of this intersection.
            pub fn $offset(&self) -> I { index(self.offset) }
            /// Nonzero length of this intersection in bytes.
            pub fn len(&self) -> I { index(self.view.len) }
            /// Always `false`; yielded spans are nonempty.
            pub fn is_empty(&self) -> bool { false }
            /// Half-open byte range of this intersection as `usize`.
            pub fn $range(&self) -> Range<usize> { self.offset..self.offset + self.view.len }
            /// Returns `true` if every byte in this span is marked handled (or untracked).
            pub fn all_handled(&self) -> bool { self.view.all_handled() }
            /// Acknowledge bytes relative to the start of this handle.
            /// Panics if the range is inverted or exceeds the span length.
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
span!(
    /// Supply the requested bytes of a region. Offsets are relative to the field or indexed element.
    ReadRegion, offset, range, D: ByteSink, S: ByteSource; &'a mut D
);
span!(
    /// Consume the requested bytes of a region. Offsets are relative to the field or indexed element.
    WriteRegion, offset, range, D: ByteSink, S: ByteSource; &'a S
);
span!(
    /// Supply bytes for one exposed padding span. Offsets are relative to the block.
    ReadPadding, block_offset, block_range, D: ByteSink; &'a mut D
);
span!(
    /// Consume or ignore one exposed padding span. Offsets are relative to the block.
    WritePadding, block_offset, block_range, S: ByteSource; &'a S
);

macro_rules! region {
    ($name:ident, $io:ident) => {
        impl<I: AccessIndex, D: ByteSink + ?Sized, S: ByteSource + ?Sized>
            $name<'_, I, D, S>
        {
            /// Field-relative starting byte offset as `usize`.
            pub fn offset_usize(&self) -> usize {
                self.offset
            }
            /// Intersection length in bytes as `usize`.
            pub fn len_usize(&self) -> usize {
                self.view.len
            }
            /// Lend exactly this intersection to another block.
            pub fn request(&mut self) -> Request<'_, I, D, S> {
                Request {
                    offset: self.offset(),
                    view: self
                        .view
                        .sub(0..self.view.len, |data| Io::$io(*data)),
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
            /// Fill the entire span with `byte` and mark it handled.
            pub fn fill(self, byte: u8) { self.view.fill(byte); }
            /// Copy `src` into the span and mark it handled. Panics on length mismatch.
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
            /// Discard the span and mark it handled.
            pub fn ignore(self) { self.view.finish(); }
            /// Copy the span into `dst` and mark it handled. Panics on length mismatch.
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
