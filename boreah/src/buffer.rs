// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use core::{fmt, ops::Range};

mod sealed {
    pub trait Index {}
}

/// Unsigned address and length type of a request.
pub trait AccessIndex:
    sealed::Index + Copy + Eq + Ord + fmt::Debug + TryFrom<usize> + TryInto<usize>
{
    /// Add a byte count, returning `None` on overflow.
    fn checked_add_bytes(self, count: usize) -> Option<Self>;
    /// Subtract a mapping origin, returning `None` on underflow.
    fn checked_sub(self, origin: Self) -> Option<Self>;
}

macro_rules! indices {
    ($($ty:ty),*) => {$(
        impl sealed::Index for $ty {}
        impl AccessIndex for $ty {
            fn checked_add_bytes(self, count: usize) -> Option<Self> {
                self.checked_add(Self::try_from(count).ok()?)
            }
            fn checked_sub(self, origin: Self) -> Option<Self> { self.checked_sub(origin) }
        }
    )*};
}
indices!(u8, u16, u32, u64, usize);

/// Storage whose length stays constant for the duration of the transfer.
pub trait ByteBuffer {
    /// Total number of bytes addressable in this backing.
    fn len(&self) -> usize;
    /// Returns `true` when the backing holds zero bytes.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Guest write storage. In-bounds copies must always succeed in full.
pub trait ByteSource: ByteBuffer {
    /// Copy `dst.len()` bytes starting at `offset` into `dst`.
    fn read_at(&self, offset: usize, dst: &mut [u8]);
}

/// Guest read storage. In-bounds copies must always succeed in full.
pub trait ByteSink: ByteBuffer {
    /// Copy all bytes from `src` into storage starting at `offset`.
    fn write_at(&mut self, offset: usize, src: &[u8]);
}

impl ByteBuffer for [u8] {
    fn len(&self) -> usize {
        self.len()
    }
}
impl ByteSource for [u8] {
    #[inline]
    fn read_at(&self, offset: usize, dst: &mut [u8]) {
        dst.copy_from_slice(&self[offset..][..dst.len()]);
    }
}
impl ByteSink for [u8] {
    #[inline]
    fn write_at(&mut self, offset: usize, src: &[u8]) {
        self[offset..][..src.len()].copy_from_slice(src);
    }
}
impl<const N: usize> ByteBuffer for [u8; N] {
    fn len(&self) -> usize {
        N
    }
}
impl<const N: usize> ByteSource for [u8; N] {
    #[inline]
    fn read_at(&self, offset: usize, dst: &mut [u8]) {
        self.as_slice().read_at(offset, dst)
    }
}
impl<const N: usize> ByteSink for [u8; N] {
    #[inline]
    fn write_at(&mut self, offset: usize, src: &[u8]) {
        self.as_mut_slice().write_at(offset, src)
    }
}

/// Error returned when validating, tracking, or rebasing a [`Request`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RequestError {
    /// Transfer length is zero.
    Empty,
    /// Requested length exceeds the supplied buffer.
    ShortBuffer,
    /// Buffer length does not fit in the index type `I`.
    LengthOverflow,
    /// Last addressed byte overflows the index type `I`.
    AddressOverflow,
    /// Coverage slice length differs from the request length.
    CoverageLengthMismatch,
    /// Request already carries a coverage slice (including inherited coverage).
    AlreadyTracked,
    /// Rebase origin exceeds the request offset.
    RebaseUnderflow,
}
impl fmt::Display for RequestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Empty => "empty transfer",
            Self::ShortBuffer => "transfer exceeds the available buffer",
            Self::LengthOverflow => {
                "transfer length does not fit the index type"
            }
            Self::AddressOverflow => {
                "last byte address does not fit the index type"
            }
            Self::CoverageLengthMismatch => {
                "coverage length differs from transfer length"
            }
            Self::AlreadyTracked => "request already has coverage",
            Self::RebaseUnderflow => "origin exceeds the request offset",
        })
    }
}
impl core::error::Error for RequestError {}

/// Per-byte acknowledgments for a complete request, including forwarded bytes.
///
/// [`Request::track`] clears one flag per byte. Automatic transfers (including
/// ignored writes and filled reads) mark their bytes handled. For a manual
/// access, supply or consume the value, or explicitly acknowledge a write
/// with [`ignore`](crate::WriteSource::ignore). Dropping a handle leaves
/// its bytes unmarked. The read phase of a read-modify-write marks no bytes.
/// The requested bytes count once you handle the dependent write.
///
/// Borrowing a region or padding slice with [`bytes()`](crate::WriteRegion::bytes)
/// or [`bytes_mut()`](crate::ReadRegion::bytes_mut) leaves coverage unchanged.
/// Call [`mark_handled(range)`](crate::ReadRegion::mark_handled) with a range
/// relative to the start of that slice. Without tracking, `all_handled()` on
/// cursors and spans always returns `true`.
///
/// # Tracking a read across two mappings
///
/// [`Cursor::all_handled`](crate::Cursor::all_handled) covers only the bytes
/// inside its block. Forward the remainder to the second page and check the
/// original coverage to verify the entire read.
///
/// ```
/// use boreah::{Coverage, Request, reg_block};
///
/// #[reg_block(backed)]
/// #[repr(C)]
/// struct Page { bytes: [u8; 4] }
///
/// let mut first = Page { bytes: *b"abcd" };
/// let mut second = Page { bytes: *b"efgh" };
/// let mut dst = [0; 3];
/// let mut flags = [false; 3];
/// let mut coverage = Coverage::new(&mut flags);
/// let request = Request::read(3usize, &mut dst)?.track(&mut coverage)?;
///
/// let mut cursor = Page::access(request);
/// cursor.apply(&mut first);
/// assert!(cursor.all_handled()); // Just the byte in the first page.
/// let rest = cursor.into_remainder().unwrap().rebase(Page::SIZE)?;
/// Page::access(rest).apply(&mut second);
/// assert!(coverage.all_handled()); // All three bytes.
/// assert_eq!(&dst, b"def");
/// # Ok::<_, boreah::RequestError>(())
/// ```
#[derive(Debug)]
pub struct Coverage<'a>(&'a mut [bool]);
impl<'a> Coverage<'a> {
    /// Wrap a caller-supplied flag slice for attaching via [`Request::track`].
    pub fn new(flags: &'a mut [bool]) -> Self {
        Self(flags)
    }
    /// Number of bytes tracked by this coverage slice.
    pub fn len(&self) -> usize {
        self.0.len()
    }
    /// Returns `true` when the coverage slice has length zero.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    /// Returns `true` if every tracked byte has been marked handled.
    pub fn all_handled(&self) -> bool {
        self.first_unhandled().is_none()
    }
    /// Index of the first unhandled byte in request order, if any.
    pub fn first_unhandled(&self) -> Option<usize> {
        self.0.iter().position(|b| !b)
    }
}

/// Direction of a guest transfer and the corresponding storage borrow.
pub enum Io<'a, D: ?Sized = [u8], S: ?Sized = [u8]> {
    /// Destination for bytes supplied by the device.
    Read(&'a mut D),
    /// Source of bytes written by the guest.
    Write(&'a S),
}
impl<D: ByteSink + ?Sized, S: ByteSource + ?Sized> Io<'_, D, S> {
    fn available(&self) -> usize {
        match self {
            Self::Read(d) => d.len(),
            Self::Write(s) => s.len(),
        }
    }
}

// The storage borrow always refers to the original backing. Only the coverage
// slice is narrowed physically when creating a subview.
pub(crate) struct View<'a, B> {
    pub data: B,
    pub start: usize,
    pub len: usize,
    pub flags: Option<&'a mut [bool]>,
}

impl<'a, B> View<'a, B> {
    pub fn sub<'b, C>(
        &'b mut self,
        range: Range<usize>,
        map: impl FnOnce(&'b mut B) -> C,
    ) -> View<'b, C> {
        assert!(range.start <= range.end && range.end <= self.len);
        View {
            data: map(&mut self.data),
            start: self.start.checked_add(range.start).unwrap(),
            len: range.len(),
            flags: self.flags.as_deref_mut().map(|f| &mut f[range]),
        }
    }

    pub fn all_handled(&self) -> bool {
        self.flags.as_deref().is_none_or(|f| f.iter().all(|b| *b))
    }

    pub fn mark(&mut self, range: Range<usize>) {
        assert!(range.start <= range.end && range.end <= self.len);
        if let Some(flags) = &mut self.flags {
            flags[range].fill(true);
        }
    }
    pub fn finish(mut self) {
        self.mark(0..self.len)
    }
}

impl<D: ByteSink + ?Sized> View<'_, &mut D> {
    // Preserve the array width for full register loads, even across a
    // non-inlined call. Regions and partial loads still pass slices.
    pub fn put(self, bytes: &(impl AsRef<[u8]> + ?Sized)) {
        let bytes = bytes.as_ref();
        assert_eq!(bytes.len(), self.len);
        self.data.write_at(self.start, bytes);
        self.finish();
    }

    pub fn fill(self, byte: u8) {
        let chunk = [byte; 64];
        for n in (0..self.len).step_by(chunk.len()) {
            self.data.write_at(
                self.start + n,
                &chunk[..chunk.len().min(self.len - n)],
            );
        }
        self.finish();
    }
}
impl<S: ByteSource + ?Sized> View<'_, &S> {
    pub fn copy(self, dst: &mut [u8]) {
        assert_eq!(dst.len(), self.len);
        self.data.read_at(self.start, dst);
        self.finish();
    }
}

/// A nonempty, address-checked transfer. A cursor can forward a suffix
/// without copying either the backing storage or its coverage.
///
/// Use [`Self::read`] or [`Self::write`] for a whole slice, or [`Self::read_len`]
/// or [`Self::write_len`] for a prefix of a staging buffer. The offset selects
/// the [`AccessIndex`] type `I` (`u8`, `u16`, `u32`, `u64` or `usize`). The length
/// and last addressed byte must both fit in `I`. This check is independent of
/// the block size. Use [`Cursor::has_remainder`](crate::Cursor::has_remainder)
/// to check containment before any transfers take place.
///
/// For custom buffers, implement [`ByteBuffer`] and either [`ByteSink`] for
/// guest reads or [`ByteSource`] for guest writes. Construct the request
/// with [`Self::from_sink`], [`Self::from_source`] or [`Self::new`].
pub struct Request<
    'a,
    I: AccessIndex = usize,
    D: ByteSink + ?Sized = [u8],
    S: ByteSource + ?Sized = [u8],
> {
    pub(crate) offset: I,
    pub(crate) view: View<'a, Io<'a, D, S>>,
}

impl<I: AccessIndex, D: ByteSink + ?Sized, S: ByteSource + ?Sized> fmt::Debug
    for Request<'_, I, D, S>
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let direction = match self.view.data {
            Io::Read(_) => "Read",
            Io::Write(_) => "Write",
        };
        f.debug_struct(direction)
            .field("offset", &self.offset)
            .field("length", &self.view.len)
            .finish()
    }
}

impl<'a, I: AccessIndex> Request<'a, I> {
    /// Read into the complete destination slice.
    pub fn read(offset: I, dst: &'a mut [u8]) -> Result<Self, RequestError> {
        Self::from_sink(offset, dst)
    }
    /// Read into the first `len` bytes of the destination.
    pub fn read_len(
        offset: I,
        len: I,
        dst: &'a mut [u8],
    ) -> Result<Self, RequestError> {
        Self::from_sink_len(offset, len, dst)
    }
    /// Write the complete source slice.
    pub fn write(offset: I, src: &'a [u8]) -> Result<Self, RequestError> {
        Self::from_source(offset, src)
    }
    /// Write only the first `len` bytes of the source.
    pub fn write_len(
        offset: I,
        len: I,
        src: &'a [u8],
    ) -> Result<Self, RequestError> {
        Self::from_source_len(offset, len, src)
    }
}
impl<'a, I: AccessIndex, D: ByteSink + ?Sized> Request<'a, I, D> {
    /// Read into a custom destination, inferring its length and type.
    pub fn from_sink(offset: I, dst: &'a mut D) -> Result<Self, RequestError> {
        Self::new(offset, Io::Read(dst))
    }
    /// Read into a prefix of a custom destination.
    pub fn from_sink_len(
        offset: I,
        len: I,
        dst: &'a mut D,
    ) -> Result<Self, RequestError> {
        Self::new_len(offset, len, Io::Read(dst))
    }
}
impl<'a, I: AccessIndex, S: ByteSource + ?Sized> Request<'a, I, [u8], S> {
    /// Write from a custom source, inferring its length and type.
    pub fn from_source(offset: I, src: &'a S) -> Result<Self, RequestError> {
        Self::new(offset, Io::Write(src))
    }
    /// Write from a prefix of a custom source.
    pub fn from_source_len(
        offset: I,
        len: I,
        src: &'a S,
    ) -> Result<Self, RequestError> {
        Self::new_len(offset, len, Io::Write(src))
    }
}

impl<'a, I: AccessIndex, D: ByteSink + ?Sized, S: ByteSource + ?Sized>
    Request<'a, I, D, S>
{
    /// Use the full backing when a handler accepts both directions.
    /// The length and last byte address must both fit the index type.
    pub fn new(offset: I, io: Io<'a, D, S>) -> Result<Self, RequestError> {
        let len = io.available();
        I::try_from(len).map_err(|_| RequestError::LengthOverflow)?;
        Self::checked(offset, len, io)
    }

    /// Use a prefix of the active backing. Construction never transfers bytes.
    pub fn new_len(
        offset: I,
        len: I,
        io: Io<'a, D, S>,
    ) -> Result<Self, RequestError> {
        let len = len.try_into().map_err(|_| RequestError::ShortBuffer)?;
        if len > io.available() {
            return Err(RequestError::ShortBuffer);
        }
        Self::checked(offset, len, io)
    }

    fn checked(
        offset: I,
        len: usize,
        io: Io<'a, D, S>,
    ) -> Result<Self, RequestError> {
        if len == 0 {
            return Err(RequestError::Empty);
        }
        // The exclusive end may be one beyond the largest representable address.
        offset
            .checked_add_bytes(len - 1)
            .ok_or(RequestError::AddressOverflow)?;
        Ok(Self { offset, view: View { data: io, start: 0, len, flags: None } })
    }
    /// Starting byte offset relative to the current block.
    pub fn offset(&self) -> I {
        self.offset
    }
    /// Nonzero transfer length in bytes.
    pub fn len(&self) -> I {
        index(self.view.len)
    }
    /// Always `false`; validated requests are nonempty.
    pub fn is_empty(&self) -> bool {
        false
    }

    /// Attach and clear exactly one flag per requested byte.
    pub fn track(
        mut self,
        coverage: &'a mut Coverage<'_>,
    ) -> Result<Self, RequestError> {
        if self.view.flags.is_some() {
            return Err(RequestError::AlreadyTracked);
        }
        if coverage.0.len() != self.view.len {
            return Err(RequestError::CoverageLengthMismatch);
        }
        coverage.0.fill(false);
        self.view.flags = Some(coverage.0);
        Ok(self)
    }

    /// Subtract a mapping origin without changing the view or its flags.
    pub fn rebase(mut self, origin: I) -> Result<Self, RequestError> {
        self.offset = self
            .offset
            .checked_sub(origin)
            .ok_or(RequestError::RebaseUnderflow)?;
        Ok(self)
    }

    pub(crate) fn suffix(mut self, skip: usize) -> Option<Self> {
        if skip == self.view.len {
            return None;
        }
        self.offset = self.offset.checked_add_bytes(skip).unwrap();
        self.view.len -= skip;
        self.view.start = self.view.start.checked_add(skip).unwrap();
        self.view.flags = self.view.flags.map(|f| &mut f[skip..]);
        Some(self)
    }
}

// All coordinates converted here are bounded by a validated request length
// or the address of a byte in that request.
pub(crate) fn index<I: AccessIndex>(n: usize) -> I {
    I::try_from(n).ok().expect("validated request coordinate")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{Direction, Engine};

    // Exercise the same failed conversion as a u64 bus on a 32-bit host.
    // This implementation is available only to the runtime's unit tests.
    indices!(u128);

    #[test]
    fn unrepresentable_host_offset_forwards_the_entire_request() {
        let offset = usize::MAX as u128 + 1;
        let mut flags = [true; 2];
        let mut coverage = Coverage::new(&mut flags);
        let request = Request::write(offset, b"ab")
            .unwrap()
            .track(&mut coverage)
            .unwrap();
        let mut cursor = Engine::<(), _, _, _, _>::new(request, 32, []);
        assert!(cursor.has_remainder());
        assert!(cursor.all_handled());
        let Direction::Write(mut writer) = cursor.direction() else { panic!() };
        assert!(
            writer
                .advance(|_, _| panic!("empty prefix reached the decoder"))
                .is_none()
        );
        let rest = cursor.into_remainder().unwrap();
        assert_eq!((rest.offset(), rest.len()), (offset, 2));
        assert_eq!(rest.rebase(offset).unwrap().offset(), 0);
        assert_eq!(flags, [false; 2]);
    }
}
