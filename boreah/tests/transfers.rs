// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::cell::RefCell;

use boreah::{
    AccessIndex, ByteBuffer, ByteSink, ByteSource, Coverage, Io, Request,
    RequestError, RequestError::*, Step, reg_block,
};

#[reg_block]
#[repr(C)]
struct Channel {
    status: u16,
    count: u16,
}

#[reg_block]
#[repr(C)]
struct Regs {
    control: u32,
    #[reg(region)]
    channel: Channel,
    #[reg(region)]
    window: [u8; 4096],
}

#[test]
fn borrowed_scratch_can_be_reused_for_the_remainder() -> Result<(), RequestError>
{
    fn access<'a, 's, B: boreah::RegBlock>(
        request: Request<'a, u16>,
        scratch: &'s mut B::Scratch,
    ) -> boreah::BorrowedCursor<'a, 's, B, u16> {
        B::access_with_scratch(request, scratch)
    }

    let mut dst = [0; 2];
    let mut scratch = [0; Channel::SCRATCH_SIZE];
    let mut first =
        access::<Channel>(Request::read(3u16, &mut dst)?, &mut scratch);
    let Some(Step::Read(ChannelRead::Count(out))) = first.next() else {
        panic!()
    };
    out.put_bytes(b"ab");
    let rest = first.into_remainder().unwrap().rebase(4)?;
    let mut next = access::<Channel>(rest, &mut scratch);
    let Some(Step::Read(ChannelRead::Status(out))) = next.next() else {
        panic!()
    };
    out.put_bytes(b"cd");
    assert!(next.next().is_none());
    assert_eq!(&dst, b"bc");
    Ok(())
}

#[test]
fn crossing_write_lends_exact_views_and_reports_skipped_child_bytes()
-> Result<(), RequestError> {
    assert_eq!(Regs::SCRATCH_SIZE, 4);
    assert_eq!(Channel::SCRATCH_SIZE, 2);
    let src = [0xaa, 0xbb, 1, 2, 3, 4, 5, 6];
    let mut flags = [true; 8];
    let mut coverage = Coverage::new(&mut flags);
    let mut cursor =
        Regs::access(Request::write(2u16, &src)?.track(&mut coverage)?);
    let Some(Step::Read(RegsRead::Control(out))) = cursor.next() else {
        panic!()
    };
    out.set(u32::from_ne_bytes([0x11, 0x22, 0x33, 0x44]));
    let Some(Step::Write(RegsWrite::Control(input))) = cursor.next() else {
        panic!()
    };
    assert_eq!(input.get().to_ne_bytes(), [0x11, 0x22, 0xaa, 0xbb]);

    let Some(Step::Write(RegsWrite::Channel(mut part))) = cursor.next() else {
        panic!()
    };
    assert_eq!(part.range(), 0..4);
    assert!(std::ptr::eq(part.bytes(), &src[2..6]));
    let mut child = Channel::access(part.request());
    assert!(!child.has_remainder());
    let Some(Step::Write(ChannelWrite::Status(input))) = child.next() else {
        panic!()
    };
    assert_eq!(input.get().to_ne_bytes(), [1, 2]);
    assert!(matches!(child.next(), Some(Step::Write(ChannelWrite::Count(_)))));
    assert!(child.next().is_none());
    assert!(!part.all_handled());

    let Some(Step::Write(RegsWrite::Window(part))) = cursor.next() else {
        panic!()
    };
    assert!(std::ptr::eq(part.bytes(), &src[6..]));
    let mut window = [0; 4];
    let range = part.range();
    part.copy_to(&mut window[range]);
    assert_eq!(window, [5, 6, 0, 0]);
    assert!(cursor.next().is_none());
    assert!(!cursor.all_handled());
    assert_eq!(coverage.first_unhandled(), Some(4));
    assert_eq!(flags, [true, true, true, true, false, false, true, true]);
    Ok(())
}

#[test]
fn partial_child_write_runs_two_merges() -> Result<(), RequestError> {
    let mut cursor = Regs::access(Request::write(5u8, &[7, 8])?);
    let Some(Step::Write(RegsWrite::Channel(mut part))) = cursor.next() else {
        panic!()
    };
    let req = part.request();
    assert_eq!((req.offset(), req.len()), (1u8, 2u8));
    let mut child = Channel::access(req);
    let Some(Step::Read(ChannelRead::Status(out))) = child.next() else {
        panic!()
    };
    out.put_bytes(&[1, 2]);
    let Some(Step::Write(ChannelWrite::Status(input))) = child.next() else {
        panic!()
    };
    assert_eq!(input.get().to_ne_bytes(), [1, 7]);
    let Some(Step::Read(ChannelRead::Count(out))) = child.next() else {
        panic!()
    };
    out.put_bytes(&[3, 4]);
    let Some(Step::Write(ChannelWrite::Count(input))) = child.next() else {
        panic!()
    };
    assert_eq!(input.get().to_ne_bytes(), [8, 4]);
    assert!(child.next().is_none());
    assert!(child.into_remainder().is_none());
    assert!(cursor.next().is_none());
    Ok(())
}

#[test]
fn manual_region_marks_are_relative_to_the_lent_slice()
-> Result<(), RequestError> {
    let mut dst = [0; 514];
    let start = dst.as_mut_ptr();
    let mut flags = [true; 512];
    let mut coverage = Coverage::new(&mut flags);
    let mut cursor = Regs::access(
        Request::read_len(40u32, 512, &mut dst)?.track(&mut coverage)?,
    );
    let Some(Step::Read(RegsRead::Window(mut part))) = cursor.next() else {
        panic!()
    };
    assert_eq!((part.offset_usize(), part.len_usize()), (32, 512));
    assert_eq!(part.range(), 32..544);
    assert_eq!(part.bytes_mut().as_mut_ptr(), start);
    part.bytes_mut().fill(5);
    assert!(!part.all_handled());
    part.mark_handled(0..24);
    part.mark_handled(0..24);
    part.mark_handled(20..26);
    part.mark_handled(27..512);
    assert!(cursor.next().is_none());
    assert_eq!(coverage.first_unhandled(), Some(26));
    assert_eq!(flags.iter().filter(|&&b| !b).count(), 1);
    assert_eq!(dst[..512], [5; 512]);
    assert_eq!(dst[512..], [0; 2]);
    Ok(())
}

#[reg_block]
#[repr(C)]
struct Page {
    bytes: [u8; 8],
}

#[test]
fn forward_or_discard_a_fixed_suffix() -> Result<(), RequestError> {
    for (finish_prefix, forward) in [(true, true), (true, false), (false, true)]
    {
        let mut dst = [9; 4];
        let mut flags = [true; 4];
        let mut coverage = Coverage::new(&mut flags);
        let mut cursor = Page::access(
            Request::read(6usize, &mut dst)?.track(&mut coverage)?,
        );
        assert!(cursor.has_remainder());
        if finish_prefix {
            let Some(Step::Read(PageRead::Bytes(out))) = cursor.next() else {
                panic!()
            };
            out.set(*b"ABCDEFGH");
            assert!(cursor.next().is_none());
        }
        assert_eq!(cursor.all_handled(), finish_prefix);
        let rest = cursor.into_remainder().unwrap();
        assert_eq!((rest.offset(), rest.len()), (8, 2));
        if forward {
            let mut reserved = Page::access(rest.rebase(Page::SIZE)?);
            assert!(!reserved.has_remainder());
            let Some(Step::Read(reg)) = reserved.next() else { panic!() };
            reg.fill(0xff);
            assert!(reserved.next().is_none());
        }
        assert_eq!(&dst[..2], if finish_prefix { b"GH" } else { &[9, 9] });
        assert_eq!(dst[2..], if forward { [0xff; 2] } else { [9; 2] });
        assert_eq!(coverage.all_handled(), finish_prefix && forward);
        assert_eq!(coverage.first_unhandled(), flags.iter().position(|b| !b));
        assert_eq!(flags, [finish_prefix, finish_prefix, forward, forward]);
    }
    Ok(())
}

// A virtual source can advertise the maximum length without allocating it.
struct Zeros(usize);
impl ByteBuffer for Zeros {
    fn len(&self) -> usize {
        self.0
    }
}
impl ByteSource for Zeros {
    fn read_at(&self, offset: usize, dst: &mut [u8]) {
        assert!(offset <= self.0 && dst.len() <= self.0 - offset);
        dst.fill(0);
    }
}

fn check_limits<I: AccessIndex>(
    max: I,
    penultimate: I,
) -> Result<(), RequestError> {
    let n = |v: usize| I::try_from(v).ok().unwrap();
    let mut dst = [0; 2];
    assert_eq!(Request::read(max, &mut dst).err(), Some(AddressOverflow));
    assert_eq!(Request::write(max, &[1])?.offset(), max);
    let mut outside = Page::access(Request::write(penultimate, &[3, 4])?);
    assert!(outside.next().is_none());
    let rest = outside.into_remainder().unwrap();
    assert_eq!((rest.offset(), rest.len()), (penultimate, n(2)));
    let mut exact = Page::access(rest.rebase(max.checked_sub(n(7)).unwrap())?);
    assert!(!exact.has_remainder());
    let Some(Step::Read(reg)) = exact.next() else { panic!() };
    reg.fill(0);
    let Some(Step::Write(PageWrite::Bytes(input))) = exact.next() else {
        panic!()
    };
    assert_eq!(input.get(), [0, 0, 0, 0, 0, 0, 3, 4]);
    assert!(exact.into_remainder().is_none());

    if let Ok(len) = max.try_into() {
        let source = Zeros(len);
        assert_eq!(Request::from_source(n(1), &source)?.len(), max);
        assert_eq!(
            Request::from_source(n(2), &source).err(),
            Some(AddressOverflow)
        );
        if let Some(longer) = len.checked_add(1) {
            assert_eq!(
                Request::from_source(n(0), &Zeros(longer)).err(),
                Some(LengthOverflow)
            );
        }
    } else {
        assert_eq!(
            Request::from_source_len(n(0), max, &Zeros(usize::MAX)).err(),
            Some(ShortBuffer)
        );
    }
    let mut sink = Split::default();
    let src = Source::default();
    for error in [
        Request::read_len(n(0), n(3), &mut dst).err(),
        Request::write_len(n(0), n(3), &dst).err(),
        Request::from_sink_len(n(0), n(13), &mut sink).err(),
        Request::from_source_len(n(0), n(13), &src).err(),
        Request::<I, Split, Source>::new_len(n(0), n(13), Io::Read(&mut sink))
            .err(),
        Request::<I, Split, Source>::new_len(n(0), n(13), Io::Write(&src))
            .err(),
    ] {
        assert_eq!(error, Some(ShortBuffer));
    }
    assert_eq!(Request::from_sink(max, &mut sink).err(), Some(AddressOverflow));
    assert_eq!(Request::from_source(max, &src).err(), Some(AddressOverflow));
    assert!(sink.calls.is_empty());
    assert!(src.calls.borrow().is_empty());
    Ok(())
}

#[test]
fn checked_constructors_and_high_addresses() -> Result<(), RequestError> {
    check_limits(u8::MAX, u8::MAX - 1)?;
    check_limits(u16::MAX, u16::MAX - 1)?;
    check_limits(u32::MAX, u32::MAX - 1)?;
    check_limits(u64::MAX, u64::MAX - 1)?;
    check_limits(usize::MAX, usize::MAX - 1)?;
    assert_eq!(Request::write(0usize, &[]).err(), Some(Empty));
    assert_eq!(Request::read_len(0u16, 0, &mut [0]).err(), Some(Empty));
    assert_eq!(Request::write(0u8, &[0; 256]).err(), Some(LengthOverflow));
    assert_eq!(
        Request::write(1u8, &[0])?.rebase(2).err(),
        Some(RebaseUnderflow)
    );
    Ok(())
}

#[test]
fn tracking_rejects_a_mismatch_and_prioritizes_inherited_coverage()
-> Result<(), RequestError> {
    let mut other_flags = [true; 3];
    let mut other = Coverage::new(&mut other_flags);
    let req = Request::write(6u8, &[0; 4])?;
    assert_eq!(req.track(&mut other).err(), Some(CoverageLengthMismatch));
    let mut flags = [true; 4];
    let mut coverage = Coverage::new(&mut flags);
    let req = Request::write(6u8, &[0; 4])?.track(&mut coverage)?;
    let mut cursor = Regs::access(req);
    let Some(Step::Write(RegsWrite::Channel(mut part))) = cursor.next() else {
        panic!()
    };
    part.mark_handled(0..1);
    assert_eq!(part.request().track(&mut other).err(), Some(AlreadyTracked));
    assert_eq!(flags, [true, false, false, false]);
    assert_eq!(other_flags, [true; 3]);
    Ok(())
}

// Logical neighbors live in different banks. Neither backing implements Debug.
#[derive(Default)]
struct Split {
    banks: [[u8; 6]; 2],
    calls: Vec<(usize, usize)>,
}
impl ByteBuffer for Split {
    fn len(&self) -> usize {
        12
    }
}
impl ByteSink for Split {
    fn write_at(&mut self, offset: usize, src: &[u8]) {
        self.calls.push((offset, src.len()));
        for (i, &byte) in (offset..).zip(src) {
            self.banks[i % 2][i / 2] = byte;
        }
    }
}

#[derive(Default)]
struct Source {
    banks: [[u8; 6]; 2],
    calls: RefCell<Vec<(usize, usize)>>,
}
impl ByteBuffer for Source {
    fn len(&self) -> usize {
        12
    }
}
impl ByteSource for Source {
    fn read_at(&self, offset: usize, dst: &mut [u8]) {
        self.calls.borrow_mut().push((offset, dst.len()));
        for (i, byte) in (offset..).zip(dst) {
            *byte = self.banks[i % 2][i / 2];
        }
    }
}

// A byte-only field without Debug or RegisterValue.
#[repr(transparent)]
struct Opaque([u8; 4]);

#[reg_block]
#[repr(C)]
struct Chunk {
    #[reg(padding)]
    gap: [u8; 2],
    data: Opaque,
}

#[reg_block]
#[repr(C)]
struct Frame {
    #[reg(indexed, region)]
    chunks: [Chunk; 2],
}

// Frame bytes 3..12 contain a partial field, padding, and a full field.
// The two remaining bytes belong to the next mapping's Status register.
fn transfer<D: ByteSink + ?Sized, S: ByteSource + ?Sized>(
    req: Request<'_, u16, D, S>,
    data: &mut [[u8; 4]; 2],
    status: &mut u16,
) -> Result<(), RequestError> {
    let mut flags = [false; 11];
    let mut coverage = Coverage::new(&mut flags);
    let mut scratch = [0xa5; Frame::SCRATCH_SIZE];
    let mut frame =
        Frame::access_with_scratch(req.track(&mut coverage)?, &mut scratch);
    for (i, expected) in [(0, 3..6), (1, 0..6)] {
        let handled = match frame.next().unwrap() {
            Step::Read(FrameRead::Chunks(index, mut part)) => {
                assert_eq!((index, part.range()), (i, expected));
                run_chunk(part.request(), &mut data[i]);
                part.all_handled()
            }
            Step::Write(FrameWrite::Chunks(index, mut part)) => {
                assert_eq!((index, part.range()), (i, expected));
                run_chunk(part.request(), &mut data[i]);
                part.all_handled()
            }
        };
        assert!(handled);
    }
    assert!(frame.next().is_none());
    assert!(frame.all_handled());
    let rest = frame.into_remainder().unwrap().rebase(12)?;
    assert_eq!((rest.offset(), rest.len()), (0, 2));
    let mut channel = Channel::access(rest);
    match channel.next().unwrap() {
        Step::Read(ChannelRead::Status(out)) => out.set(*status),
        Step::Write(ChannelWrite::Status(input)) => *status = input.get(),
        step => panic!("{step:?}"),
    }
    assert!(channel.next().is_none());
    assert!(coverage.all_handled());
    Ok(())
}

fn run_chunk<D: ByteSink + ?Sized, S: ByteSource + ?Sized>(
    req: Request<'_, u16, D, S>,
    data: &mut [u8; 4],
) {
    let mut child = Chunk::access(req).with_padding_fill(0xee);
    assert!(!child.has_remainder());
    while let Some(step) = child.next() {
        match step {
            Step::Read(ChunkRead::Data(out)) => out.put_bytes(data),
            Step::Write(ChunkWrite::Data(input)) => input.copy_to(data),
        }
    }
    assert!(child.all_handled());
}

const INPUT: [u8; 12] = *b"abcdefghijkl";
const EXPECTED: [u8; 12] = *b"abc\xee\xeefghijkl";

fn round_trip<B: ByteSource + ByteSink + ?Sized>(
    buf: &mut B,
) -> Result<(), RequestError> {
    assert_eq!(buf.len(), 12);
    let mut data = [[0; 4]; 2];
    let mut status = 0;
    transfer(Request::from_source_len(3, 11, buf)?, &mut data, &mut status)?;
    assert_eq!(data, [*b"\0abc", *b"fghi"]);
    assert_eq!(status.to_ne_bytes(), *b"jk");
    buf.write_at(0, &[0; 11]);
    transfer(Request::from_sink_len(3, 11, buf)?, &mut data, &mut status)
}

#[test]
fn nested_transfers_preserve_both_backing_types_and_absolute_indices()
-> Result<(), RequestError> {
    assert_eq!(Frame::SCRATCH_SIZE, 0);
    let mut array = INPUT;
    round_trip(&mut array)?;
    assert_eq!(array, EXPECTED);
    let mut slice = INPUT;
    round_trip(&mut slice[..])?;
    assert_eq!(slice, EXPECTED);

    let banks = [*b"acegik", *b"bdfhjl"];
    let src = Source { banks, ..Source::default() };
    let mut data = [[0; 4]; 2];
    let mut status = 0;
    let req: Request<'_, u16, Split, Source> =
        Request::new_len(3, 11, Io::Write(&src))?;
    transfer(req, &mut data, &mut status)?;
    assert_eq!(src.banks, banks);
    assert_eq!(*src.calls.borrow(), [(0, 3), (5, 4), (9, 2)]);
    assert_eq!(data, [*b"\0abc", *b"fghi"]);
    assert_eq!(status.to_ne_bytes(), *b"jk");

    let mut sink = Split::default();
    sink.banks[1][5] = b'l';
    let req: Request<'_, u16, Split, Source> =
        Request::new_len(3, 11, Io::Read(&mut sink))?;
    transfer(req, &mut data, &mut status)?;
    assert_eq!(sink.calls, [(0, 3), (3, 2), (5, 4), (9, 2)]);
    let bytes: [u8; 12] = std::array::from_fn(|i| sink.banks[i % 2][i / 2]);
    assert_eq!(bytes, EXPECTED);
    Ok(())
}

#[test]
fn formatting_reports_coordinates_without_access_or_acknowledgment()
-> Result<(), RequestError> {
    let src = Source::default();
    let mut flags = [true; 2];
    let mut coverage = Coverage::new(&mut flags);
    let req = Request::from_source_len(9u16, 2, &src)?.track(&mut coverage)?;
    let mut frame = Frame::access(req);
    let step = frame.next().unwrap();
    let trace = format!("{step:?}");
    for item in ["Write", "Chunks", "index: 1", "offset: 3", "length: 2"] {
        assert!(trace.contains(item), "{trace}");
    }
    let Step::Write(FrameWrite::Chunks(1, mut part)) = step else { panic!() };
    let mut chunk = Chunk::access(part.request()).expose_padding();
    let read = chunk.next().unwrap();
    let trace = format!("{read:?}");
    for item in ["Read", "Data", "width: 4"] {
        assert!(trace.contains(item), "{trace}");
    }
    assert!(src.calls.borrow().is_empty());
    // Skipping the old value must suppress the paired write.
    assert!(chunk.next().is_none());
    assert!(!part.all_handled());
    assert!(frame.next().is_none());
    assert_eq!(flags, [false; 2]);
    assert!(src.calls.borrow().is_empty());

    let mut sink = Split::default();
    let req: Request<'_, u16, Split, Source> =
        Request::new(1, Io::Read(&mut sink))?;
    let mut chunk = Chunk::access(req).expose_padding();
    let trace = format!("{:?}", chunk.next().unwrap());
    for item in ["ReadPadding", "block_offset: 1", "length: 1"] {
        assert!(trace.contains(item), "{trace}");
    }
    assert!(matches!(
        chunk.next(),
        Some(boreah::Step::Read(ChunkRead::Data(_)))
    ));
    assert!(sink.calls.is_empty());
    Ok(())
}

#[test]
fn repeated_tracking_never_resets_a_prefix_or_suffix()
-> Result<(), RequestError> {
    let mut original = [true; 4];
    let mut first = Coverage::new(&mut original);
    let mut replacement = [true; 4];
    let mut second = Coverage::new(&mut replacement);
    let request = Request::write(6usize, b"data")?.track(&mut first)?;
    assert_eq!(request.track(&mut second).err(), Some(AlreadyTracked));
    assert_eq!(first.first_unhandled(), Some(0));
    assert!(second.all_handled());

    let mut dst = [0; 4];
    let request = Request::read(6usize, &mut dst)?.track(&mut first)?;
    let mut cursor = Page::access(request);
    let Some(Step::Read(r)) = cursor.next() else { panic!() };
    r.fill(0xef);
    let tail = cursor.into_remainder().unwrap();
    assert_eq!(tail.track(&mut second).err(), Some(AlreadyTracked));
    assert!(second.all_handled());
    assert_eq!(original, [true, true, false, false]);
    Ok(())
}

#[test]
fn handles_steps_and_cursors_are_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Request<'_>>();
    assert_send_sync::<boreah::Cursor<'_, Regs>>();
    assert_send_sync::<boreah::BorrowedCursor<'_, '_, Regs>>();
    assert_send_sync::<RegsStep<'_>>();
    assert_send_sync::<RegsExposedStep<'_>>();
    assert_send_sync::<boreah::ReadTarget<'_, *const ()>>();
    assert_send_sync::<boreah::WriteSource<'_, *const ()>>();
    assert_send_sync::<boreah::ReadRegion<'_>>();
    assert_send_sync::<boreah::WriteRegion<'_>>();
    assert_send_sync::<boreah::ReadPadding<'_>>();
    assert_send_sync::<boreah::WritePadding<'_>>();
}

#[test]
fn coverage_metadata_debug_and_write_len() -> Result<(), RequestError> {
    let mut empty = [];
    let cov_empty = Coverage::new(&mut empty);
    assert!(cov_empty.is_empty());
    assert_eq!(cov_empty.len(), 0);

    let mut flags = [false; 2];
    let mut coverage = Coverage::new(&mut flags);
    assert!(!coverage.is_empty());
    assert_eq!(coverage.len(), 2);
    assert!(format!("{coverage:?}").contains("Coverage"));

    let src = [0x11, 0x22, 0x99, 0x88];
    let mut cursor = Channel::access(
        Request::write_len(0u16, 2, &src)?.track(&mut coverage)?,
    );
    let Some(Step::Write(ChannelWrite::Status(input))) = cursor.next() else {
        panic!()
    };
    assert_eq!(input.get().to_ne_bytes(), [0x11, 0x22]);
    assert!(cursor.next().is_none());
    assert!(coverage.all_handled());
    Ok(())
}

#[test]
fn lend_region_to_handler_with_a_shared_lifetime() -> Result<(), RequestError> {
    struct Memory<'a>(&'a [u8]);

    impl ByteBuffer for Memory<'_> {
        fn len(&self) -> usize {
            self.0.len()
        }
    }
    impl ByteSource for Memory<'_> {
        fn read_at(&self, offset: usize, dst: &mut [u8]) {
            self.0.read_at(offset, dst);
        }
    }

    // Each step must be able to shorten the lifetime of the borrowed source.
    fn take<'a>(
        region: boreah::WriteRegion<'a, usize, [u8], Memory<'a>>,
    ) -> [u8; 2] {
        let mut bytes = [0; 2];
        region.copy_to(&mut bytes);
        bytes
    }

    #[reg_block(write_only)]
    #[repr(C)]
    struct Port {
        #[reg(indexed, region)]
        data: [[u8; 2]; 2],
    }

    let bytes = *b"abcd";
    let mem = Memory(&bytes);
    let mut cursor = Port::access(Request::from_source(0usize, &mem)?);
    let mut seen = Vec::new();
    while let Some(Step::Write(PortWrite::Data(i, r))) = cursor.next() {
        seen.push((i, take(r)));
    }
    assert_eq!(seen, [(0, *b"ab"), (1, *b"cd")]);
    Ok(())
}
