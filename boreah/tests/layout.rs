// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

#![no_std]
#![forbid(unsafe_code)]
#![deny(warnings)]

use boreah::{Coverage, Padding, Request, Step, reg_block};
use core::mem::{align_of, offset_of, size_of};

const N: usize = 2;
type Counters = [u32; N + 1];

#[reg_block(module = bank, read = Fetch, write = Store,
            step = Action, exposed_step = Event)]
#[repr(C, align(8))]
pub struct Bank {
    mode: u8,
    #[reg(padding)]
    reserved: [u8; 2],
    #[reg(indexed, name = Count, read_name = Value, write_name = Set)]
    counters: Counters,
    end: u8,
}

const _: () = {
    assert!(Bank::SIZE == 24);
    assert!(Bank::HAS_PADDING);
    assert!(Bank::SCRATCH_SIZE == 4 && Bank::MAX_FIELD_SIZE == 12);
    assert!(bank::Field::Count.range().start == 4);
    assert!(bank::Field::Count.range().end == 16);
    assert!(matches!(Bank::locate(14), Some(bank::Field::Count)));
    assert!(Bank::locate(usize::MAX).is_none());
    assert!(Bank::locate(2).is_none());
};

#[test]
fn every_subrange_matches_the_byte_map() {
    use bank::Field::*;
    let mut model = [0xec; Bank::SIZE];
    model[0] = 1;
    model[4..16].copy_from_slice(b"ABCDEFGHIJKL");
    model[16] = 2;
    assert_eq!(Bank::FIELDS, [Mode, Count, End]);
    assert_eq!(Count.name(), "counters");
    for (pos, &byte) in model.iter().enumerate() {
        let field = Bank::locate(pos);
        assert_eq!(field.is_none(), byte == 0xec);
        if let Some(field) = field {
            assert!(field.range().contains(&pos));
        }
        for end in pos + 1..=model.len() {
            let len = end - pos;
            let mut automatic = [0; Bank::SIZE];
            let request = Request::read(pos, &mut automatic[..len]).unwrap();
            let mut cursor: boreah::Cursor<'_, bank::Block> =
                bank::Block::access(request).with_padding_fill(0xec);
            while let Some(step) = cursor.next() {
                let step: bank::Action<'_> = step;
                let Step::Read(reg) = step else { panic!() };
                let field = reg.field();
                let index = reg.index();
                match reg {
                    bank::Fetch::Mode(h) => h.set(1),
                    bank::Fetch::Value(i, h) => {
                        assert_eq!((field, index), (Count, Some(i)));
                        h.put_bytes(&model[4 + i * 4..8 + i * 4]);
                    }
                    bank::Fetch::End(h) => h.set(2),
                }
            }
            assert_eq!(&automatic[..len], &model[pos..end]);

            let mut scratch = [0xab; 4];
            let mut flags = [true; Bank::SIZE];
            let mut coverage = Coverage::new(&mut flags[..len]);
            let request = Request::write(pos, &model[pos..end])
                .unwrap()
                .track(&mut coverage)
                .unwrap();
            let cursor: boreah::BorrowedCursor<'_, '_, Bank> =
                Bank::access_with_scratch(request, &mut scratch);
            let mut exposed = cursor.expose_padding();
            let mut next = pos;
            while let Some(step) = exposed.next() {
                let step: bank::Event<'_> = step;
                match step {
                    Step::Read(reg) => reg.fill(0),
                    Step::Write(reg) => {
                        let field = Bank::locate(next).unwrap();
                        assert_eq!(reg.field(), field);
                        if let bank::Store::Set(i, h) = reg {
                            assert_eq!(i, (next - 4) / 4);
                            let start = 4 + i * 4;
                            let stop = end.min(start + 4);
                            let mut expected = [0; 4];
                            expected[next - start..stop - start]
                                .copy_from_slice(&model[next..stop]);
                            assert_eq!(h.get().to_ne_bytes(), expected);
                            next = stop;
                        } else {
                            reg.ignore();
                            next += 1;
                        }
                    }
                    Step::Padding(Padding::Write(h)) => {
                        let stop =
                            end.min(if next < 4 { 4 } else { Bank::SIZE });
                        assert_eq!(h.block_range(), next..stop);
                        assert_eq!(h.bytes(), &model[next..stop]);
                        h.ignore();
                        next = stop;
                    }
                    _ => panic!(),
                }
            }
            assert_eq!(next, end);
            assert!(coverage.all_handled());
        }
    }
}

#[reg_block]
#[repr(C, packed)]
struct Gap {
    a: u8,
    #[reg(padding)]
    b: u8,
    c: u16,
}

#[reg_block]
#[repr(C, packed(2))]
struct Packed {
    flag: u8,
    #[reg(indexed)]
    data: [u32; N + 1],
}

const _: () = {
    assert!(Gap::HAS_PADDING && Gap::SIZE == 4);
    assert!(Gap::__boreah_part(4, 1).is_none());
    assert!(Gap::__boreah_part(0, 0).is_none());
    assert!(Gap::__boreah_part(1, usize::MAX).unwrap().field.is_none());
    assert!(Packed::__boreah_part(11, usize::MAX).unwrap().index == 2);
    assert!(PackedField::Data.offset() == 2);
};

#[reg_block]
#[repr(C)]
struct EmptyMap {
    #[reg(padding)]
    bytes: [u8; 5],
}

#[test]
fn padding_only_and_restricted_maps() {
    assert_eq!(EmptyMap::FIELDS.len(), 0);
    assert_eq!((EmptyMap::MAX_FIELD_SIZE, EmptyMap::SCRATCH_SIZE), (0, 0));
    let mut dst = [10; 4];
    let mut c = EmptyMap::access(Request::read(2u8, &mut dst).unwrap())
        .with_padding_fill(9);
    let step: Option<EmptyMapStep> = c.next();
    assert!(step.is_none());
    assert!(c.has_remainder());
    assert_eq!(dst, [9, 9, 9, 10]);
    let mut flags = [false; 4];
    let mut coverage = Coverage::new(&mut flags);
    let req =
        Request::read(2u8, &mut dst).unwrap().track(&mut coverage).unwrap();
    let mut c = EmptyMap::access(req).expose_padding();
    let event: EmptyMapExposedStep<'_, u8> = c.next().unwrap();
    let Step::Padding(Padding::Read(mut p)) = event else { panic!() };
    assert_eq!((p.block_offset(), p.len()), (2, 3));
    p.bytes_mut().fill(3);
    assert!(!p.all_handled());
    p.mark_handled(0..3);
    assert!(c.all_handled());
    assert_eq!(flags, [true, true, true, false]);
    assert_eq!(dst, [3, 3, 3, 10]);
}

mod relative {
    pub type Word = u16;
    pub const LENGTH: usize = 3;
    pub mod maps {
        use boreah::reg_block;

        #[reg_block(layout = "private")]
        #[repr(C, align(16))]
        pub struct SubBlock {
            #[reg(indexed)]
            data: [super::Word; super::LENGTH],
        }

        #[reg_block(module = visible, layout = "keep")]
        #[repr(C)]
        pub(super) struct Block {
            #[reg(indexed)]
            words: [super::Word; super::LENGTH],
        }
    }

    pub fn check() {
        assert_eq!(maps::visible::Block::SIZE, maps::Block::SIZE);
        assert_eq!(maps::visible::Field::Words.size(), 6);
    }
}

#[reg_block(module = outer, layout = "private")]
#[repr(C)]
pub struct Block {
    #[reg(indexed, region)]
    children: [relative::maps::sub_block::Block; 2],
    tail: u8,
}

#[test]
fn opaque_layout_keeps_alignment_and_relative_names() {
    use relative::maps::sub_block;
    relative::check();
    assert_eq!(size_of::<sub_block::Block>(), 16);
    assert_eq!(align_of::<sub_block::Block>(), 16);
    assert_eq!(outer::Field::Tail.offset(), 32);
    assert_eq!(offset_of!(Bank, counters), bank::Field::Count.offset());
    let mut dst = [0; 3];
    let mut c = outer::Block::access(Request::read(15u16, &mut dst).unwrap());
    for i in 0..2 {
        let Some(Step::Read(outer::Read::Children(index, mut part))) = c.next()
        else {
            panic!()
        };
        assert_eq!(index, i);
        let mut child =
            sub_block::Block::access(part.request()).expose_padding();
        assert!(!child.has_remainder());
        match child.next().unwrap() {
            Step::Padding(Padding::Read(p)) => {
                assert_eq!(p.block_range(), 15..16);
                p.fill(3);
            }
            Step::Read(sub_block::Read::Data(0, h)) => {
                h.set(u16::from_ne_bytes([4, 5]))
            }
            _ => panic!(),
        }
    }
    assert_eq!(dst, [3, 4, 5]);
}

// Gating the whole block must also gate all of its generated names.
#[cfg(not(debug_assertions))]
#[reg_block]
#[repr(C)]
struct Conditional {
    x: u32,
}

#[cfg(debug_assertions)]
#[reg_block]
#[repr(C)]
struct Conditional {
    x: u8,
}

#[test]
fn whole_block_cfg() {
    assert_eq!(Conditional::SIZE, if cfg!(debug_assertions) { 1 } else { 4 });
    assert_eq!(Conditional::locate(0), Some(ConditionalField::X));
}
