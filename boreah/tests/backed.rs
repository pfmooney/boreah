// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use boreah::{
    ByteBuffer, ByteSink, ByteSource, Coverage, Io, Padding, RegisterValue,
    Request, RequestError, Step, reg_block,
};

// Use the opposite of native order on every host.
#[repr(transparent)]
#[derive(Clone, Copy)]
struct Swapped(u16);

impl RegisterValue for Swapped {
    type Bytes = [u8; 2];

    fn from_bytes(bytes: Self::Bytes) -> Self {
        Self(u16::from_ne_bytes(bytes).swap_bytes())
    }

    fn to_bytes(self) -> Self::Bytes {
        self.0.swap_bytes().to_ne_bytes()
    }
}

macro_rules! packed_layout {
    ($name:ident $(, $option:ident)?) => {
        #[reg_block($($option)?)]
        #[repr(C, packed)]
        #[derive(Clone, Copy)]
        struct $name {
            #[reg(padding)]
            gap: u8,
            #[reg(indexed)]
            words: [u16; 2],
            special: Swapped,
            #[reg(partial_write = "zero")]
            mask: u16,
            #[reg(read_only)]
            status: u16,
            #[reg(write_only(fill = 0xe0))]
            command: u16,
        }
    };
}
packed_layout!(Manual);
packed_layout!(Packed, backed);

impl Packed {
    fn bytes(self) -> [u8; 13] {
        let [a, b] = self.words[0].to_ne_bytes();
        let [c, d] = self.words[1].to_ne_bytes();
        let [f, e] = self.special.0.to_ne_bytes();
        let [g, h] = self.mask.to_ne_bytes();
        let [i, j] = self.status.to_ne_bytes();
        let [k, l] = self.command.to_ne_bytes();
        [self.gap, a, b, c, d, e, f, g, h, i, j, k, l]
    }

    fn handle(&mut self, step: ManualStep<'_, usize, Buffer, Buffer>) {
        match step {
            Step::Read(ManualRead::Words(i, out)) => out.set(self.words[i]),
            Step::Read(ManualRead::Special(out)) => out.set(self.special),
            Step::Read(ManualRead::Mask(out)) => out.set(self.mask),
            Step::Read(ManualRead::Status(out)) => out.set(self.status),
            Step::Write(ManualWrite::Words(i, input)) => {
                self.words[i] = input.get()
            }
            Step::Write(ManualWrite::Special(input)) => {
                self.special = input.get()
            }
            Step::Write(ManualWrite::Mask(input)) => self.mask = input.get(),
            Step::Write(ManualWrite::Command(input)) => {
                self.command = input.get()
            }
        }
    }
}

struct Buffer([u8; 13]);
impl ByteBuffer for Buffer {
    fn len(&self) -> usize {
        self.0.len()
    }
}
impl ByteSource for Buffer {
    fn read_at(&self, offset: usize, dst: &mut [u8]) {
        self.0.read_at(offset, dst);
    }
}
impl ByteSink for Buffer {
    fn write_at(&mut self, offset: usize, src: &[u8]) {
        self.0.write_at(offset, src);
    }
}

fn check_ranges(
    drive: impl Fn(Request<'_, usize, Buffer, Buffer>, &mut Packed),
) -> Result<(), RequestError> {
    let original = Packed {
        gap: b'-',
        words: [u16::from_ne_bytes(*b"ab"), u16::from_ne_bytes(*b"cd")],
        special: Swapped(u16::from_ne_bytes(*b"fe")),
        mask: u16::from_ne_bytes(*b"gh"),
        status: u16::from_ne_bytes(*b"ij"),
        command: u16::from_ne_bytes(*b"kl"),
    };
    let src = Buffer(*b"ABCDEFGHIJKLM");
    for start in 0..Packed::SIZE {
        for end in start + 1..=Packed::SIZE {
            for write in [false, true] {
                let mut copy = original;
                let mut expected = original.bytes();
                let mut dst = Buffer([0xcc; 13]);
                let mut readback = dst.0;
                let len = end - start;
                let io = if write {
                    // Clear both zero-extending fields only if touched.
                    for range in [7..9, 11..13] {
                        if start < range.end && end > range.start {
                            expected[range].fill(0);
                        }
                    }
                    expected[start..end].copy_from_slice(&src.0[..len]);
                    expected[0] = original.gap;
                    expected[9..11]
                        .copy_from_slice(&original.status.to_ne_bytes());
                    Io::Write(&src)
                } else {
                    let visible = b"\0abcdefghij\xe0\xe0";
                    readback[..len].copy_from_slice(&visible[start..end]);
                    Io::Read(&mut dst)
                };
                let mut flags = [false; 13];
                let mut coverage = Coverage::new(&mut flags[..len]);
                drive(
                    Request::new_len(start, len, io)?.track(&mut coverage)?,
                    &mut copy,
                );
                assert!(coverage.all_handled());
                assert_eq!(
                    copy.bytes(),
                    expected,
                    "{start}..{end}, write={write}"
                );
                assert_eq!(dst.0, readback, "{start}..{end}, write={write}");
                assert_eq!(original.bytes(), *b"-abcdefghijkl");
            }
        }
    }
    Ok(())
}

#[test]
fn all_packed_subranges_match_address_order_bytes() -> Result<(), RequestError>
{
    assert_eq!(Packed::SCRATCH_SIZE, 0);
    assert_eq!(Manual::SCRATCH_SIZE, 2);
    check_ranges(|request, regs| {
        let mut cursor = Manual::access(request);
        while let Some(step) = cursor.next() {
            regs.handle(step);
        }
    })?;
    check_ranges(|request, regs| {
        let mut scratch = [0xff; Manual::SCRATCH_SIZE];
        let mut cursor = Manual::access_with_scratch(request, &mut scratch);
        while let Some(step) = cursor.next() {
            regs.handle(step);
        }
    })?;
    check_ranges(|request, regs| Packed::access(request).apply(regs))?;
    check_ranges(|request, regs| {
        Packed::access_with_scratch(request, &mut []).apply(regs)
    })?;
    check_ranges(|request, regs| {
        let step: Option<PackedStep> = Packed::access(request).next_with(regs);
        assert!(step.is_none());
    })?;
    check_ranges(|request, regs| {
        let mut cursor = Packed::access_with_scratch(request, &mut []);
        assert!(cursor.next_with(regs).is_none());
    })
}

#[reg_block(backed)]
#[repr(C)]
struct Page {
    data: [u8; 4096],
}

#[test]
fn apply_preserves_the_unhandled_suffix_for_forwarding()
-> Result<(), RequestError> {
    assert_eq!(Page::SCRATCH_SIZE, 0);
    let mut page = Page { data: [0; 4096] };
    let mut flags = [false; 4];
    let mut coverage = Coverage::new(&mut flags);
    let mut cursor =
        Page::access(Request::write(4094usize, b"abcd")?.track(&mut coverage)?);
    cursor.apply(&mut page);
    assert!(cursor.all_handled());
    assert!(cursor.has_remainder());
    assert_eq!(&page.data[4094..], b"ab");
    assert_eq!(&page.data[..2], &[0; 2]);
    let rest = cursor.into_remainder().unwrap();
    assert_eq!((rest.offset(), rest.len()), (4096, 2));
    let mut next = Page::access(rest.rebase(4096)?);
    assert!(!next.all_handled());
    next.apply(&mut page);
    assert_eq!(&page.data[..2], b"cd");
    assert!(coverage.all_handled());
    Ok(())
}

#[reg_block(backed)]
#[repr(C)]
struct QueueRegs {
    address: u64,
    length: u32,
    #[reg(notify(write))]
    control: u16,
    #[reg(read_only, notify(read))]
    events: u16,
    #[reg(manual, partial_write = "zero")]
    status: u16,
}

struct Queue {
    regs: QueueRegs,
    enabled: bool,
}

impl Queue {
    fn handle(&mut self, step: QueueRegsStep<'_>) {
        match step {
            Step::Read(QueueRegsRead::Status(out)) => out.set(self.regs.status),
            Step::Write(QueueRegsWrite::Status(input)) => {
                self.regs.status &= !input.get()
            }
            Step::Notify(QueueRegsNotify::ControlWritten) => {
                self.enabled = self.regs.control & 1 != 0;
            }
            Step::Notify(QueueRegsNotify::EventsRead) => self.regs.events = 0,
        }
    }

    fn emulate(&mut self, request: Request<'_>, scratch: &mut [u8; 2]) {
        let mut cursor = QueueRegs::access_with_scratch(request, scratch);
        assert!(!cursor.has_remainder());
        while let Some(step) = cursor.next_with(&mut self.regs) {
            self.handle(step);
        }
        assert!(cursor.all_handled());
    }
}

#[test]
fn mixed_queue_commits_before_notifying_and_lends_steps_to_the_device()
-> Result<(), RequestError> {
    assert_eq!(QueueRegs::SCRATCH_SIZE, 2);
    let mut queue = Queue {
        regs: QueueRegs {
            address: 0,
            length: 0,
            control: 0,
            events: u16::from_ne_bytes(*b"ev"),
            status: u16::MAX,
        },
        enabled: false,
    };
    let mut scratch = [0x55; 2];
    queue.emulate(Request::write(7, b"abcde")?, &mut scratch);
    assert_eq!(queue.regs.address.to_ne_bytes(), *b"\0\0\0\0\0\0\0a");
    assert_eq!(queue.regs.length.to_ne_bytes(), *b"bcde");
    assert_eq!(scratch, [0x55; 2]);

    queue.emulate(Request::write(12, &[1, 1, 0, 0, 0xf0])?, &mut scratch);
    assert!(queue.enabled);
    assert_eq!(queue.regs.status.to_ne_bytes(), [0x0f, 0xff]);
    let mut dst = [0; 6];
    queue.emulate(Request::read(12, &mut dst)?, &mut scratch);
    assert_eq!(dst, [1, 1, b'e', b'v', 0x0f, 0xff]);
    assert_eq!(queue.regs.events, 0);
    Ok(())
}

#[test]
fn exposed_write_resumes_through_the_last_partial_register()
-> Result<(), RequestError> {
    #[reg_block(backed)]
    #[repr(C)]
    struct Mixed {
        data: u8,
        #[reg(notify(write))]
        trigger: u8,
        #[reg(padding)]
        reserved: [u8; 2],
        #[reg(manual)]
        mask: u16,
    }

    let mut regs = Mixed {
        data: 0,
        trigger: 0,
        reserved: [0; 2],
        mask: u16::from_ne_bytes(*b"xy"),
    };
    let mut flags = [false; 5];
    let mut coverage = Coverage::new(&mut flags);
    let request = Request::write(0usize, b"abcde")?.track(&mut coverage)?;
    let mut cursor = Mixed::access(request).expose_padding();

    assert!(matches!(
        cursor.next_with(&mut regs),
        Some(Step::Notify(MixedNotify::TriggerWritten))
    ));
    assert_eq!([regs.data, regs.trigger], *b"ab");
    let Some(Step::Padding(Padding::Write(pad))) = cursor.next_with(&mut regs)
    else {
        panic!()
    };
    assert_eq!(pad.bytes(), b"cd");
    pad.ignore();

    // The read reserves the final byte. Its write still has to run.
    let Some(Step::Read(MixedRead::Mask(out))) = cursor.next_with(&mut regs)
    else {
        panic!()
    };
    assert!(out.is_rmw());
    out.set(regs.mask);
    assert!(!cursor.all_handled());
    let Some(Step::Write(MixedWrite::Mask(input))) =
        cursor.next_with(&mut regs)
    else {
        panic!()
    };
    regs.mask = input.get();
    assert_eq!(regs.mask.to_ne_bytes(), *b"ey");
    assert!(cursor.next_with(&mut regs).is_none());
    assert!(coverage.all_handled());
    Ok(())
}

#[reg_block(backed, notify = Event)]
#[repr(C)]
struct Signals {
    #[reg(name = Control, notify(read, write))]
    ctrl: u16,
    #[reg(indexed, notify(read, write))]
    slots: [u16; 2],
    #[reg(read_only, notify(read))]
    state: u8,
    #[reg(write_only(fill = 0xfe), notify(write))]
    trigger: u8,
    #[reg(padding)]
    gap: [u8; 2],
    #[reg(notify(read))]
    data: [u8; 4096],
}

impl Signals {
    fn new() -> Self {
        Self {
            ctrl: u16::from_ne_bytes(*b"ab"),
            slots: [u16::from_ne_bytes(*b"cd"), u16::from_ne_bytes(*b"ef")],
            state: b'g',
            trigger: b'h',
            gap: *b"ij",
            data: [0x77; 4096],
        }
    }
}

#[test]
fn notification_only_metadata_and_partial_same_value_stores()
-> Result<(), RequestError> {
    use Event::*;
    const fn identity(event: Event) -> (SignalsField, Option<usize>) {
        (event.field(), event.index())
    }
    const IDS: [(SignalsField, Option<usize>); 4] = [
        identity(ControlRead),
        identity(ControlWritten),
        identity(SlotsRead(1)),
        identity(SlotsWritten(0)),
    ];
    assert_eq!(
        IDS,
        [
            (SignalsField::Control, None),
            (SignalsField::Control, None),
            (SignalsField::Slots, Some(1)),
            (SignalsField::Slots, Some(0)),
        ]
    );
    assert_eq!(Signals::SCRATCH_SIZE, 0);
    assert_eq!(Signals::locate(4), Some(SignalsField::Slots));
    assert_eq!(Signals::FIELDS[0], SignalsField::Control);
    let mut regs = Signals::new();
    let mut cursor = Signals::access(Request::write(1usize, b"bcdefXhYZ")?);
    for expected in
        [ControlWritten, SlotsWritten(0), SlotsWritten(1), TriggerWritten]
    {
        let step: SignalsStep = cursor.next_with(&mut regs).unwrap();
        let Step::Notify(event) = step;
        assert_eq!(event, expected);
    }
    assert!(cursor.next_with(&mut regs).is_none());
    assert_eq!(regs.state, b'g');
    assert_eq!(regs.gap, *b"ij");
    Ok(())
}

#[test]
fn notification_stops_after_commit_and_resume_sees_handler_changes()
-> Result<(), RequestError> {
    use Event::*;
    let mut regs = Signals::new();
    let mut flags = [false; 7];
    let mut coverage = Coverage::new(&mut flags);
    let mut cursor = Signals::access(
        Request::write(1usize, b"1234567")?.track(&mut coverage)?,
    );
    assert!(matches!(
        cursor.next_with(&mut regs),
        Some(Step::Notify(ControlWritten))
    ));
    assert_eq!(regs.ctrl.to_ne_bytes(), *b"a1");
    assert_eq!(regs.slots[0].to_ne_bytes(), *b"cd");
    assert!(!cursor.all_handled());
    assert_eq!(flags, [true, false, false, false, false, false, false]);

    let mut dst = [0; 8];
    let mut cursor = Signals::access(Request::read(0usize, &mut dst)?);
    for expected in [ControlRead, SlotsRead(0), SlotsRead(1), StateRead] {
        let Some(Step::Notify(event)) = cursor.next_with(&mut regs) else {
            panic!()
        };
        assert_eq!(event, expected);
        if event == ControlRead {
            regs.ctrl = 0;
            regs.slots[0] = u16::from_ne_bytes(*b"XY");
        }
    }
    assert!(cursor.next_with(&mut regs).is_none());
    assert_eq!(dst, *b"a1XYefg\xfe");
    Ok(())
}

#[test]
fn exposed_padding_alternates_with_notifications() -> Result<(), RequestError> {
    let mut regs = Signals::new();
    let mut dst = [0; 4];
    let mut cursor =
        Signals::access(Request::read(7u8, &mut dst)?).expose_padding();
    let step: SignalsExposedStep<'_, u8> = cursor.next_with(&mut regs).unwrap();
    let Step::Padding(Padding::Read(out)) = step else { panic!() };
    assert_eq!(out.block_range(), 8..10);
    out.fill(0x55);
    assert!(matches!(
        cursor.next_with(&mut regs),
        Some(Step::Notify(Event::DataRead))
    ));
    assert!(cursor.next_with(&mut regs).is_none());
    assert_eq!(dst, [0xfe, 0x55, 0x55, 0x77]);

    let mut cursor =
        Signals::access(Request::write(7u8, b"abcd")?).expose_padding();
    assert!(matches!(
        cursor.next_with(&mut regs),
        Some(Step::Notify(Event::TriggerWritten))
    ));
    let Some(Step::Padding(Padding::Write(input))) =
        cursor.next_with(&mut regs)
    else {
        panic!()
    };
    assert_eq!(input.bytes(), b"bc");
    input.ignore();
    assert!(cursor.next_with(&mut regs).is_none());
    assert_eq!(regs.gap, *b"ij");
    assert_eq!(regs.data[0], b'd');
    Ok(())
}

#[repr(transparent)]
struct Opaque([u8; 2]);

#[reg_block(backed)]
#[repr(C)]
struct Window {
    #[reg(indexed, manual)]
    values: [Opaque; 2],
    #[reg(region)]
    buffer: [u8; 16],
    tail: u8,
}

#[test]
fn byte_only_manual_elements_and_regions_leave_instance_untouched()
-> Result<(), RequestError> {
    assert_eq!(Window::SCRATCH_SIZE, 2);
    let mut regs = Window {
        values: [Opaque([0; 2]), Opaque([0; 2])],
        buffer: [0; 16],
        tail: 0,
    };
    let mut cursor = Window::access(Request::write(1usize, b"abcde")?);
    let mut values = [*b"XY", *b"ZW"];
    let mut indices = Vec::new();
    let mut buffer = [0; 2];
    while let Some(step) = cursor.next_with(&mut regs) {
        match step {
            Step::Read(WindowRead::Values(i, out)) => {
                indices.push(i);
                out.put_bytes(&values[i]);
            }
            Step::Write(WindowWrite::Values(i, input)) => {
                indices.push(i);
                input.copy_to(&mut values[i]);
            }
            Step::Read(WindowRead::Buffer(_)) => panic!(),
            Step::Write(WindowWrite::Buffer(input)) => {
                input.copy_to(&mut buffer)
            }
        }
    }
    assert_eq!(indices, [0, 0, 1]);
    assert_eq!(values, [*b"Xa", *b"bc"]);
    assert_eq!(buffer, *b"de");
    assert_eq!(regs.values.map(|v| v.0), [[0; 2]; 2]);
    assert_eq!(regs.buffer, [0; 16]);
    Ok(())
}

mod scoped_backed {
    pub mod inner {
        use boreah::reg_block;

        #[reg_block(backed, module = timer)]
        #[repr(C)]
        pub(super) struct Timer {
            period: u32,
            #[reg(read_only, notify(read))]
            events: u32,
        }

        impl Timer {
            pub(super) fn new(period: u32, events: u32) -> Self {
                Self { period, events }
            }
            pub(super) fn state(&self) -> (u32, u32) {
                (self.period, self.events)
            }
            pub(super) fn clear_events(&mut self) {
                self.events = 0;
            }
        }
    }

    pub fn verify() -> Result<(), boreah::RequestError> {
        use boreah::{Request, Step};
        use inner::timer;

        let mut regs = inner::Timer::new(50, 7);
        let period = 99u32.to_ne_bytes();
        let mut cursor = timer::Block::access(Request::write(0usize, &period)?);
        assert!(cursor.next_with(&mut regs).is_none());
        assert_eq!(regs.state(), (99, 7));

        let mut dst = [0; 8];
        let mut cursor = inner::Timer::access(Request::read(0usize, &mut dst)?);
        let Some(Step::Notify(timer::Notify::EventsRead)) =
            cursor.next_with(&mut regs)
        else {
            panic!()
        };
        regs.clear_events();
        assert!(cursor.next_with(&mut regs).is_none());
        assert_eq!(&dst[..4], &99u32.to_ne_bytes());
        assert_eq!(&dst[4..], &7u32.to_ne_bytes());
        assert_eq!(regs.state(), (99, 0));
        Ok(())
    }
}

#[test]
fn backed_module_with_restricted_visibility_accesses_private_fields()
-> Result<(), RequestError> {
    scoped_backed::verify()
}
