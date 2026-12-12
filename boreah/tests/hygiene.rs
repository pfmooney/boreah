#![no_std]
#![forbid(unsafe_code)]
#![deny(warnings)]

use boreah::reg_block;

#[reg_block(module = record)]
#[repr(C)]
struct Record {
    a: [u8; Self::LENGTH],
    #[reg(padding)]
    reserved: [u8; Self::LENGTH + 1],
}

impl Record {
    const LENGTH: usize = 2;
}

#[reg_block(layout = "private")]
#[repr(C)]
struct Node {
    #[reg(region)]
    next: *const Self,
}

#[test]
fn self_refers_to_the_declared_layout() {
    assert_eq!(record::Field::A.size(), Record::LENGTH);
    assert_eq!(Record::SIZE, 5);
    assert_eq!(node::Field::Next.size(), core::mem::size_of::<*const ()>());
}

macro_rules! count {
    ($ty:ty) => {
        <$ty>::COUNT
    };
}

#[reg_block(module = device)]
#[repr(C)]
struct Device {
    #[reg(indexed)]
    data: [[u8; count!(Self)]; 3],
    tail: [u8; {
        struct Device;
        impl Device {
            const COUNT: usize = 4;
        }
        let _ = Device::COUNT;
        Self::COUNT
    }],
    #[reg(padding)]
    reserved: [u8; count!(Self)],
}

impl Device {
    const COUNT: usize = 2;
}

#[test]
fn array_lengths_keep_self_in_macros_and_shadowed_scopes() {
    assert_eq!(device::Field::Data.range(), 0..6);
    assert_eq!(device::Field::Tail.range(), 6..8);
    assert_eq!(Device::locate(8), None);
    assert_eq!(Device::SIZE, 10);
}

#[repr(transparent)]
struct Wrap<const LEN: usize>([u8; LEN]);

macro_rules! bytes {
    ($ty:ty) => {
        [u8; <$ty>::COUNT]
    };
}

#[reg_block(backed)]
#[repr(C)]
struct Scoped {
    #[reg(manual)]
    data: Wrap<
        {
            const N: usize = 4;
            core::mem::size_of::<[u8; N]>()
        },
    >,
    #[reg(region)]
    nested: Wrap<{ core::mem::size_of::<[u8; count!(Self)]>() }>,
    #[reg(region)]
    shadowed: Wrap<
        {
            struct Scoped;
            impl Scoped {
                const COUNT: usize = 7;
            }
            let _ = Scoped::COUNT;
            core::mem::size_of::<[u8; Self::COUNT]>()
        },
    >,
    stored: bytes!(Self),
}

impl Scoped {
    const COUNT: usize = 3;
}

#[test]
fn arrays_in_const_arguments_see_local_items() {
    assert_eq!(ScopedField::Data.size(), 4);
    assert_eq!(ScopedField::Nested.size(), Scoped::COUNT);
    assert_eq!(ScopedField::Shadowed.size(), Scoped::COUNT);
    assert_eq!(ScopedField::Stored.size(), Scoped::COUNT);
}

#[reg_block]
#[repr(C)]
struct Test {
    type_b: u32,
}

#[reg_block]
#[repr(C)]
struct TestType {
    b: u16,
}

#[test]
fn field_aliases_are_distinct_across_blocks() {
    assert_eq!(Test::FIELDS[0].size(), 4);
    assert_eq!(TestType::FIELDS[0].size(), 2);
}

#[allow(unused_macros)]
mod shadowed {
    macro_rules! assert {
        ($($args:tt)*) => {
            compile_error!("local assert!")
        };
    }
    macro_rules! concat {
        ($($args:tt)*) => {
            compile_error!("local concat!")
        };
    }
    macro_rules! stringify {
        ($($args:tt)*) => {
            compile_error!("local stringify!")
        };
    }

    #[boreah::reg_block(backed, field = Sized)]
    #[repr(C)]
    struct Bank {
        #[reg(indexed)]
        data: [u32; 2],
        #[reg(manual)]
        control: u8,
    }

    #[test]
    fn generated_code_uses_core_names() {
        assert_eq!(Bank::locate(8), Some(Sized::Control));
    }
}
