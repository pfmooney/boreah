// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Run with `cargo bench -p boreah --bench access`. Inspect the entry
//! points with `cargo rustc -p boreah --release --bench access -- --emit=asm`.
use boreah::{Request, Step, reg_block};
use std::{hint::black_box, time::Instant};

#[reg_block]
#[repr(C)]
struct Small {
    low: u16,
    high: u16,
}

#[reg_block]
#[repr(C)]
struct Sparse {
    first: u32,
    #[reg(padding)]
    reserved: [u8; 4088],
    last: u32,
}

#[reg_block]
#[repr(C)]
struct Bank {
    #[reg(indexed)]
    entries: [u32; 16384],
}

// Indexed arrays have one lookup arm. Use distinct fields here to exercise
// both register hits and the search for the end of a padding span.
macro_rules! interleaved {
    ($($reg:ident $gap:ident),*) => {
        #[reg_block(backed)]
        #[derive(Default)]
        #[repr(C)]
        struct Interleaved {
            $($reg: u32, #[reg(padding)] $gap: u32,)*
        }
    };
}
interleaved!(
    r00 p00, r01 p01, r02 p02, r03 p03, r04 p04, r05 p05, r06 p06, r07 p07,
    r08 p08, r09 p09, r10 p10, r11 p11, r12 p12, r13 p13, r14 p14, r15 p15,
    r16 p16, r17 p17, r18 p18, r19 p19, r20 p20, r21 p21, r22 p22, r23 p23,
    r24 p24, r25 p25, r26 p26, r27 p27, r28 p28, r29 p29, r30 p30, r31 p31
);

#[inline(never)]
fn interleaved_read(regs: &mut Interleaved, pos: usize) -> [u8; 4] {
    let mut dst = [0; 4];
    Interleaved::access(Request::read(pos, &mut dst).unwrap()).apply(regs);
    dst
}

#[inline(never)]
fn interleaved_write(regs: &mut Interleaved, pos: usize, value: u32) {
    Interleaved::access(Request::write(pos, &value.to_ne_bytes()).unwrap())
        .apply(regs);
}

#[inline(never)]
fn known_lookup() -> Option<SmallField> {
    Small::locate(2)
}

#[inline(never)]
fn dynamic_lookup(pos: usize) -> Option<SparseField> {
    Sparse::locate(pos)
}

#[inline(never)]
fn small_write(pos: usize, bytes: &[u8]) -> [u16; 2] {
    let mut values = [0x1111, 0x2222];
    let mut cursor = Small::access(Request::write(pos, bytes).unwrap());
    while let Some(step) = cursor.next() {
        match step {
            Step::Read(SmallRead::Low(h)) => h.set(values[0]),
            Step::Read(SmallRead::High(h)) => h.set(values[1]),
            Step::Write(SmallWrite::Low(h)) => values[0] = h.get(),
            Step::Write(SmallWrite::High(h)) => values[1] = h.get(),
        }
    }
    values
}

fn measure<T>(name: &str, mut run: impl FnMut(usize) -> T) {
    const COUNT: usize = 250_000;
    let start = Instant::now();
    for i in 0..COUNT {
        black_box(run(black_box(i)));
    }
    let elapsed = start.elapsed().as_secs_f64() * 1e9 / COUNT as f64;
    println!("{name:24} {elapsed:7.2} ns/op");
}

fn main() {
    // Taking the function pointer keeps the folded result visible in assembly.
    assert_eq!(black_box(known_lookup as fn() -> _)(), Some(SmallField::High));
    measure("dynamic sparse lookup", |i| dynamic_lookup(i % Sparse::SIZE));
    measure("small aligned write", |i| {
        small_write(black_box((i % 2) * 2), black_box(&[1, 2]))
    });
    measure("small crossing write", |_| {
        small_write(black_box(1), black_box(&[1, 2]))
    });
    measure("sparse read", |i| {
        let mut bytes = [0; 4];
        let mut c = Sparse::access(
            Request::read(i % Sparse::SIZE, &mut bytes).unwrap(),
        );
        while let Some(Step::Read(r)) = c.next() {
            r.fill(1);
        }
        bytes
    });
    let mut regs = Interleaved::default();
    let offset = |i: usize| (i % Interleaved::FIELDS.len()) * 8;
    measure("backed aligned write", |i| {
        interleaved_write(&mut regs, black_box(offset(i)), i as u32)
    });
    measure("backed aligned read", |i| {
        interleaved_read(&mut regs, black_box(offset(i)))
    });
    measure("backed padding read", |i| {
        interleaved_read(&mut regs, black_box(offset(i) + 4))
    });
    measure("indexed read", |i| {
        let mut bytes = [0; 4];
        let mut c =
            Bank::access(Request::read(i % Bank::SIZE, &mut bytes).unwrap());
        while let Some(Step::Read(BankRead::Entries(i, out))) = c.next() {
            out.set(i as u32);
        }
        bytes
    });
}
