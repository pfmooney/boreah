mod sealed {
    pub trait Array {}
    impl<T, const N: usize> Array for [T; N] {}
}

/// The outer dimension of an indexed register array, including type aliases.
pub trait RegisterArray: sealed::Array {
    type Element;
    const COUNT: usize;
}

impl<T, const N: usize> RegisterArray for [T; N] {
    type Element = T;
    const COUNT: usize = N;
}

/// Fixed-size byte storage used for conversions.
pub trait ByteArray: sealed::Array + AsRef<[u8]> + AsMut<[u8]> + Sized {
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
    type Bytes: ByteArray;
    fn from_bytes(bytes: Self::Bytes) -> Self;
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
