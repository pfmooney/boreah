// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

mod sealed {
    pub trait Array {}
    impl<T, const N: usize> Array for [T; N] {}
}

/// The outer dimension of an indexed register array, including type aliases.
pub trait RegisterArray: sealed::Array {
    /// Type of one independently addressed element.
    type Element;
    /// Number of elements in the outer dimension.
    const COUNT: usize;
}

impl<T, const N: usize> RegisterArray for [T; N] {
    type Element = T;
    const COUNT: usize = N;
}

/// Fixed-size byte storage used for conversions and cursor scratch.
pub trait ByteArray: sealed::Array + AsRef<[u8]> + AsMut<[u8]> + Sized {
    /// Return an array with every byte initialized to `0`.
    fn zeroed() -> Self;
}

impl<const N: usize> ByteArray for [u8; N] {
    fn zeroed() -> Self {
        [0; N]
    }
}

/// A value with an infallible, lossless address-order encoding.
///
/// `Bytes` must occupy exactly as many bytes as `Self`. All byte patterns
/// must be accepted and round-trip unchanged, including after partial writes.
/// Integers use native byte order.
pub trait RegisterValue: Sized {
    /// Fixed-size address-order byte array matching `size_of::<Self>()`.
    type Bytes: ByteArray;
    /// Decode a value from address-order bytes without panicking.
    fn from_bytes(bytes: Self::Bytes) -> Self;
    /// Encode this value into address-order bytes without panicking.
    fn to_bytes(self) -> Self::Bytes;
}

impl<const N: usize> RegisterValue for [u8; N] {
    type Bytes = Self;
    fn from_bytes(bytes: Self) -> Self {
        bytes
    }
    fn to_bytes(self) -> Self {
        self
    }
}

macro_rules! integers {
    ($($ty:ty),*) => {$(
        impl RegisterValue for $ty {
            type Bytes = [u8; size_of::<Self>()];
            fn from_bytes(bytes: Self::Bytes) -> Self { Self::from_ne_bytes(bytes) }
            fn to_bytes(self) -> Self::Bytes { self.to_ne_bytes() }
        }
    )*};
}
integers!(u8, u16, u32, u64, u128, i8, i16, i32, i64, i128);

pub(crate) fn check_width<T: RegisterValue>() {
    const {
        assert!(
            size_of::<T>() == size_of::<T::Bytes>(),
            "RegisterValue byte width mismatch"
        )
    }
}
