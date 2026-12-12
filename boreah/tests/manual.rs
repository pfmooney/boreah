#![forbid(unsafe_code)]
#![deny(warnings)]

include!("../examples/device.rs");

use boreah::{Coverage, Padding};
use std::panic::{AssertUnwindSafe, catch_unwind};

#[reg_block(backed)]
#[repr(C)]
struct StoredDevice {
    control: u16,
    #[reg(read_only)]
    status: u16,
}

#[test]
fn device_example_and_bus_boundary() -> Result<(), RequestError> {
    main()?;
    let mut c = Device::access(Request::write(1usize, &[0xaa, 0xbb])?);
    let Some(Step::Read(DeviceRead::Control(out))) = c.next() else {
        panic!()
    };
    out.set(u16::from_ne_bytes([0x11, 0x22]));
    let Some(Step::Write(DeviceWrite::Control(input))) = c.next() else {
        panic!()
    };
    assert_eq!(input.get().to_ne_bytes(), [0x11, 0xaa]);
    assert!(c.next().is_none());

    let mut stored = StoredDevice {
        control: u16::from_ne_bytes([0x11, 0x22]),
        status: u16::from_ne_bytes([0x33, 0x44]),
    };
    StoredDevice::access(Request::write(1usize, &[0xaa, 0xbb])?).apply(&mut stored);
    let mut dst = [0; 4];
    StoredDevice::access(Request::read(0usize, &mut dst)?).apply(&mut stored);
    assert_eq!(dst, [0x11, 0xaa, 0x33, 0x44]);

    let mut device = Device {
        control: 3,
        status: 7,
    };
    let outside = || Request::write(3usize, &[0xaa, 0xbb]).unwrap();
    assert!(catch_unwind(AssertUnwindSafe(|| device.emulate(outside()))).is_err());
    let route = |req| {
        let mut cursor = Device::access(req);
        if cursor.has_remainder() {
            return Err("unmapped");
        }
        Ok(cursor.next().is_some())
    };
    assert_eq!(route(outside()), Err("unmapped"));
    assert_eq!((device.control, device.status), (3, 7));
    Ok(())
}

#[reg_block]
#[repr(C, packed)]
struct Pair {
    first: u32,
    second: u32,
}

#[test]
fn skipped_merge_never_uses_stale_scratch() {
    let mut flags = [true; 2];
    let mut scratch = [0xff; Pair::SCRATCH_SIZE];
    for tracked in [true, false] {
        let mut coverage = Coverage::new(&mut flags);
        let request = Request::write(3usize, &[1, 2]).unwrap();
        let request = if tracked {
            request.track(&mut coverage).unwrap()
        } else {
            request
        };
        let mut c = Pair::access_with_scratch(request, &mut scratch);
        let Some(Step::Read(PairRead::First(out))) = c.next() else {
            panic!()
        };
        out.fill(5);
        assert_eq!(c.all_handled(), !tracked);
        let Some(Step::Write(PairWrite::First(input))) = c.next() else {
            panic!()
        };
        assert_eq!(input.get().to_ne_bytes(), [5, 5, 5, 1]);
        let Some(Step::Read(PairRead::Second(_))) = c.next() else {
            panic!()
        };
        assert!(c.next().is_none());
        assert_eq!(c.all_handled(), !tracked);
        assert_eq!(flags, [true, false]);
    }

    for acknowledge in [true, false] {
        let mut coverage = Coverage::new(&mut flags);
        let request = Request::write(1usize, &[1, 2])
            .unwrap()
            .track(&mut coverage)
            .unwrap();
        let mut c = Pair::access(request);
        let Some(Step::Read(r)) = c.next() else {
            panic!()
        };
        r.fill(0);
        assert!(!c.all_handled());
        let Some(Step::Write(w)) = c.next() else {
            panic!()
        };
        if acknowledge {
            w.ignore();
        }
        assert_eq!(c.all_handled(), acknowledge);
        assert_eq!(flags, [acknowledge; 2]);
    }

    let mut dst = [0xbb; 2];
    let mut coverage = Coverage::new(&mut flags);
    let request = Request::read(3usize, &mut dst)
        .unwrap()
        .track(&mut coverage)
        .unwrap();
    let mut c = Pair::access_with_scratch(request, &mut scratch);
    while let Some(step) = c.next() {
        match step {
            Step::Read(PairRead::First(_)) => {}
            Step::Read(PairRead::Second(out)) => out.fill(9),
            _ => panic!(),
        }
    }
    assert_eq!(flags, [false, true]);
    assert_eq!(dst, [0xbb, 9]);
}

#[reg_block(write_only(fill = 0xaf))]
#[repr(C, packed)]
struct Commands {
    #[reg(write_only, indexed)]
    fifo: [u16; 2],
    #[reg(write_only(fill = 1), region)]
    buffer: [u8; 3],
    #[reg(padding)]
    gap: u8,
    #[reg(read_only)]
    status: u16,
    #[reg(read_write, name = Event, read_name = Flags, write_name = Clear, partial_write = "zero")]
    irq: u32,
    tail: u8,
}

#[test]
fn directions_zero_extension_and_lazy_automatic_spans() {
    for drive in [false, true] {
        let mut dst = [0; 8];
        let mut flags = [true; 8];
        let mut cov = Coverage::new(&mut flags);
        let req = Request::read(0u8, &mut dst)
            .unwrap()
            .track(&mut cov)
            .unwrap();
        let mut c = Commands::access(req).with_padding_fill(3);
        assert!(!c.has_remainder() && !c.all_handled());
        if drive {
            assert!(c.next().is_none());
        }
        assert_eq!(flags, [drive; 8]);
        assert_eq!(
            dst,
            if drive {
                [0xaf, 0xaf, 0xaf, 0xaf, 1, 1, 1, 3]
            } else {
                [0; 8]
            }
        );

        let mut dst = [0; 5];
        let mut flags = [true; 5];
        let mut cov = Coverage::new(&mut flags);
        let req = Request::read(10u8, &mut dst)
            .unwrap()
            .track(&mut cov)
            .unwrap();
        let mut c = Commands::access(req);
        let Some(Step::Read(r)) = c.next() else {
            panic!()
        };
        assert_eq!(r.field(), CommandsField::Event);
        let CommandsRead::Flags(out) = r else {
            panic!()
        };
        out.fill(2);
        if drive {
            assert!(c.next().is_none());
        }
        assert_eq!(flags, [true, true, true, true, drive]);
        assert_eq!(dst, [2, 2, 2, 2, if drive { 0xaf } else { 0 }]);
    }

    let mut scratch = [0xcc; Commands::SCRATCH_SIZE];
    let mut c =
        Commands::access_with_scratch(Request::write(1u8, b"abcdefghijk").unwrap(), &mut scratch);
    let Some(Step::Write(CommandsWrite::Fifo(0, a))) = c.next() else {
        panic!()
    };
    assert_eq!(a.get().to_ne_bytes(), [0, b'a']);
    let Some(Step::Write(CommandsWrite::Fifo(1, b))) = c.next() else {
        panic!()
    };
    assert_eq!(b.get().to_ne_bytes(), *b"bc");
    let Some(Step::Write(CommandsWrite::Buffer(p))) = c.next() else {
        panic!()
    };
    assert_eq!(p.bytes(), b"def");
    p.ignore();
    let Some(Step::Write(w)) = c.next() else {
        panic!()
    };
    assert_eq!(w.field(), CommandsField::Event);
    let CommandsWrite::Clear(input) = w else {
        panic!()
    };
    assert_eq!(input.get().to_ne_bytes(), [b'j', b'k', 0, 0]);
    assert!(c.next().is_none());
    let mut c = Commands::access(Request::write(5usize, &[1]).unwrap());
    let Some(Step::Write(CommandsWrite::Buffer(p))) = c.next() else {
        panic!()
    };
    assert_eq!(p.range(), 1..2);
    p.ignore();
}

#[reg_block(read_only)]
#[repr(C)]
struct Rom {
    #[reg(region)]
    bytes: [u8; 9],
}

#[test]
fn one_empty_direction_and_ignored_writes() {
    for drive in [true, false] {
        let mut flags = [true; 2];
        let mut cov = Coverage::new(&mut flags);
        let req = Request::write(2usize, &[0; 2])
            .unwrap()
            .track(&mut cov)
            .unwrap();
        let mut c = Rom::access(req).expose_padding();
        if drive {
            let step: Option<RomExposedStep<'_>> = c.next();
            assert!(step.is_none());
        }
        assert_eq!(flags, [drive; 2]);
    }
    let mut dst = [0; 3];
    let mut c = Rom::access(Request::read(1usize, &mut dst).unwrap());
    let step: RomStep<'_> = c.next().unwrap();
    let Step::Read(r) = step;
    r.fill(2);
    assert_eq!(dst, [2; 3]);
}

#[reg_block(write_only)]
#[repr(C)]
struct Large {
    array: [u8; 4096],
}

#[test]
fn external_scratch_does_not_reserve_an_inline_array() {
    assert!(size_of::<boreah::BorrowedCursor<'_, '_, Large>>() < Large::SCRATCH_SIZE);
    assert!(size_of::<boreah::Cursor<'_, Large>>() >= Large::SCRATCH_SIZE);
    let mut dst = [11; 2];
    let mut c = Large::access(Request::read(1usize, &mut dst).unwrap()).expose_padding();
    let event: Option<LargeExposedStep<'_>> = c.next();
    assert!(event.is_none());
    assert_eq!(dst, [0, 0]);
    let mut scratch = [0x55; Large::SCRATCH_SIZE];
    let mut c = Large::access_with_scratch(Request::write(9usize, &[7]).unwrap(), &mut scratch);
    let Step::Write(LargeWrite::Array(h)) = c.next().unwrap();
    let mut expected = [0; Large::SCRATCH_SIZE];
    expected[9] = 7;
    assert_eq!(h.get(), expected);
}

#[test]
fn caller_copy_contracts_are_checked() {
    assert!(
        catch_unwind(|| {
            let mut dst = [0; 1];
            let mut c = Pair::access(Request::read(1usize, &mut dst).unwrap());
            if let Some(Step::Read(PairRead::First(h))) = c.next() {
                h.put_bytes(&[0]);
            }
        })
        .is_err()
    );
    assert!(
        catch_unwind(|| {
            let mut c = Pair::access(Request::write(0usize, &[0; 4]).unwrap());
            if let Some(Step::Write(PairWrite::First(h))) = c.next() {
                h.copy_to(&mut [0]);
            }
        })
        .is_err()
    );
    assert!(
        catch_unwind(|| {
            let mut c = Commands::access(Request::write(7usize, &[0]).unwrap()).expose_padding();
            if let Some(Step::Padding(Padding::Write(mut p))) = c.next() {
                p.mark_handled(0..2);
            }
        })
        .is_err()
    );
    assert!(
        catch_unwind(|| {
            let mut dst = [0; 1];
            let mut c = Commands::access(Request::read(7usize, &mut dst).unwrap()).expose_padding();
            if let Some(Step::Padding(Padding::Read(p))) = c.next() {
                p.put_bytes(&[1, 2]);
            }
        })
        .is_err()
    );
    assert!(
        catch_unwind(|| {
            let mut c = Commands::access(Request::write(7usize, &[1]).unwrap()).expose_padding();
            if let Some(Step::Padding(Padding::Write(p))) = c.next() {
                p.copy_to(&mut [0; 2]);
            }
        })
        .is_err()
    );
    assert!(
        catch_unwind(|| {
            let mut dst = [0; 2];
            let mut c = Rom::access(Request::read(0usize, &mut dst).unwrap());
            if let Some(Step::Read(RomRead::Bytes(r))) = c.next() {
                r.put_bytes(&[1]);
            }
        })
        .is_err()
    );
}

#[test]
fn padding_and_region_exact_copies_update_coverage() -> Result<(), RequestError> {
    let mut dst = [0; 2];
    let mut flags = [false; 2];
    let mut cov = Coverage::new(&mut flags);
    let mut c = Rom::access(Request::read(1usize, &mut dst)?.track(&mut cov)?);
    let Some(Step::Read(RomRead::Bytes(r))) = c.next() else {
        panic!()
    };
    r.put_bytes(b"xy");
    assert!(c.next().is_none() && cov.all_handled());
    assert_eq!(&dst, b"xy");

    let mut dst = [0; 1];
    let mut flags = [false; 1];
    let mut cov = Coverage::new(&mut flags);
    let mut c =
        Commands::access(Request::read(7usize, &mut dst)?.track(&mut cov)?).expose_padding();
    let Some(Step::Padding(Padding::Read(p))) = c.next() else {
        panic!()
    };
    p.put_bytes(&[0x42]);
    assert!(c.next().is_none() && cov.all_handled());
    assert_eq!(dst, [0x42]);

    let mut flags = [false; 1];
    let mut cov = Coverage::new(&mut flags);
    let mut c =
        Commands::access(Request::write(7usize, &[0x99])?.track(&mut cov)?).expose_padding();
    let Some(Step::Padding(Padding::Write(p))) = c.next() else {
        panic!()
    };
    let mut out = [0; 1];
    p.copy_to(&mut out);
    assert!(c.next().is_none() && cov.all_handled());
    assert_eq!(out, [0x99]);
    Ok(())
}

#[reg_block]
#[repr(C)]
struct Gapped {
    mode: u8,
    data: u16,
}

#[test]
fn padding_configuration_applies_to_unvisited_spans() {
    let mut dst = [0; 4];
    let mut c = Gapped::access(Request::read(0usize, &mut dst).unwrap());
    let Some(Step::Read(GappedRead::Mode(out))) = c.next() else {
        panic!()
    };
    out.set(1);
    let mut c = c.with_padding_fill(0xff);
    let Some(Step::Read(GappedRead::Data(out))) = c.next() else {
        panic!()
    };
    out.set(u16::from_ne_bytes([2, 3]));
    assert!(c.next().is_none());
    assert_eq!(dst, [1, 0xff, 2, 3]);

    let mut dst = [0; 4];
    let mut c = Gapped::access(Request::read(0usize, &mut dst).unwrap());
    let Some(Step::Read(GappedRead::Mode(out))) = c.next() else {
        panic!()
    };
    out.set(1);
    let mut c = c.expose_padding();
    let Some(Step::Padding(Padding::Read(p))) = c.next() else {
        panic!()
    };
    assert_eq!(p.block_range(), 1..2);
    p.fill(0xee);
    let Some(Step::Read(GappedRead::Data(out))) = c.next() else {
        panic!()
    };
    out.fill(4);
    assert!(c.next().is_none());
    assert_eq!(dst, [1, 0xee, 4, 4]);
}

#[repr(transparent)]
struct BigEndian(u16);

impl boreah::RegisterValue for BigEndian {
    type Bytes = [u8; 2];
    fn to_bytes(self) -> Self::Bytes {
        self.0.to_be_bytes()
    }
    fn from_bytes(bytes: Self::Bytes) -> Self {
        Self(u16::from_be_bytes(bytes))
    }
}

#[reg_block]
#[repr(C, packed)]
struct Wire {
    tag: u8,
    number: BigEndian,
}

#[test]
fn unaligned_big_endian_round_trip() {
    use boreah::RegisterValue;
    for n in 0..=u16::MAX {
        let bytes = n.to_be_bytes();
        assert_eq!(BigEndian::from_bytes(bytes).to_bytes(), bytes);
    }
    let src = [0, 0xab, 0xcd];
    let mut c = Wire::access(Request::write(1usize, &src[1..]).unwrap());
    let Some(Step::Write(WireWrite::Number(h))) = c.next() else {
        panic!()
    };
    let n = h.get();
    assert_eq!(n.0, 0xabcd);
    let mut dst = [0; 3];
    let mut c = Wire::access(Request::read(1usize, &mut dst[1..]).unwrap());
    let Some(Step::Read(WireRead::Number(h))) = c.next() else {
        panic!()
    };
    h.set(n);
    assert_eq!(src, dst);
}

#[reg_block(read_only)]
#[repr(C, packed)]
struct Restricted {
    #[reg(indexed, read_name = Counters)]
    counts: [u16; 2],
    #[reg(write_only, write_name = Command)]
    trigger: u16,
    #[reg(read_write, region)]
    window: [u8; 3],
}

#[test]
fn opposite_overrides_and_mixed_handle_acknowledgments() {
    let mut flags = [false; 9];
    let mut coverage = Coverage::new(&mut flags);
    let mut c = Restricted::access(
        Request::write(0u16, &[1; 9])
            .unwrap()
            .track(&mut coverage)
            .unwrap(),
    );
    for id in [RestrictedField::Trigger, RestrictedField::Window] {
        let Some(Step::Write(w)) = c.next() else {
            panic!()
        };
        assert_eq!(w.field(), id);
        w.ignore();
    }
    assert!(c.next().is_none() && c.all_handled());

    let mut dst = [0; 9];
    let mut c = Restricted::access(
        Request::read(0u16, &mut dst)
            .unwrap()
            .track(&mut coverage)
            .unwrap(),
    );
    for (id, index) in [
        (RestrictedField::Counts, Some(0)),
        (RestrictedField::Counts, Some(1)),
        (RestrictedField::Window, None),
    ] {
        let Some(Step::Read(r)) = c.next() else {
            panic!()
        };
        assert_eq!((r.field(), r.index()), (id, index));
        r.fill(1);
    }
    assert!(c.next().is_none() && c.all_handled());
    assert_eq!(dst, [1, 1, 1, 1, 0, 0, 1, 1, 1]);
}

#[test]
fn is_rmw_distinguishes_merge_from_partial_and_full_guest_reads() -> Result<(), RequestError> {
    #[reg_block]
    #[repr(C)]
    struct Events {
        pending: u16,
    }

    let mut pending = u16::from_ne_bytes(*b"ab");
    let mut flags = [false; 1];
    let mut coverage = Coverage::new(&mut flags);
    let mut c = Events::access(Request::write(1usize, b"c")?.track(&mut coverage)?);
    let Some(Step::Read(EventsRead::Pending(out))) = c.next() else {
        panic!()
    };
    assert!(out.is_rmw());
    out.set(pending);
    assert!(!c.all_handled());
    let Some(Step::Write(EventsWrite::Pending(input))) = c.next() else {
        panic!()
    };
    pending = input.get();
    assert_eq!(pending.to_ne_bytes(), *b"ac");
    assert!(c.next().is_none() && coverage.all_handled());

    for len in [1, 2] {
        let mut dst = [0; 2];
        let mut c = Events::access(Request::read_len(0usize, len, &mut dst)?);
        let Some(Step::Read(EventsRead::Pending(out))) = c.next() else {
            panic!()
        };
        assert!(!out.is_rmw());
        out.set(pending);
        assert!(c.next().is_none());
        assert_eq!(&dst[..len], &b"ac"[..len]);
    }
    Ok(())
}
