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

#[inline(never)]
fn known_lookup() -> Option<SmallField> {
    Small::locate(2)
}

#[inline(never)]
fn dynamic_lookup(pos: usize) -> Option<SparseField> {
    Sparse::locate(pos)
}

#[inline(never)]
fn crossing(pos: usize, bytes: &[u8]) -> [u16; 2] {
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
    assert_eq!(
        black_box(known_lookup as fn() -> _)(),
        Some(SmallField::High)
    );
    measure("dynamic sparse lookup", |i| {
        dynamic_lookup(i % Sparse::SIZE)
    });
    measure("small crossing write", |_| {
        crossing(black_box(1), black_box(&[1, 2]))
    });
    measure("sparse read", |i| {
        let mut bytes = [0; 4];
        let mut c = Sparse::access(Request::read(i % Sparse::SIZE, &mut bytes).unwrap());
        while let Some(Step::Read(r)) = c.next() {
            r.fill(1);
        }
        bytes
    });
    measure("indexed read", |i| {
        let mut bytes = [0; 4];
        let mut c = Bank::access(Request::read(i % Bank::SIZE, &mut bytes).unwrap());
        while let Some(Step::Read(BankRead::Entries(i, out))) = c.next() {
            out.set(i as u32);
        }
        bytes
    });
}
