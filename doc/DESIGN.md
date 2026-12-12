# Boreah — Byte-Oriented Register Emulation Access Helper

**Status** — Design for the first implementation. Rust spellings and
defaults remain proposals. The first version uses native byte order.
Version one supports read-modify-write (RMW) and zero extension for
partial writes. Exposing the reason for a read and attributes for expected
offsets or sizes are deferred. Runtime-sized register banks and variable
spacing between elements are outside version one.

The macro turns a C-layout register block into a byte-addressed parser.
Rust computes the target layout and scratch bound at compile time.
At runtime the caller drives a cursor over one bus request and matches
on the resulting field and padding operations. Device state and side
effects stay with the caller.

## One write across two registers

A two-byte write starts at the last byte of a control register and ends
at the first byte of a read-only status register. The device must update
one byte of control and leave status untouched.

```rust
use boreah::{reg_block, Request, RequestError, Step};

#[reg_block]
#[repr(C)]
struct Device {
    control: u16,
    #[reg(read_only)]
    status: u16,
}

impl Device {
    fn emulate(&mut self, request: Request<'_>) {
        let mut cursor = Device::access(request);
        assert!(!cursor.has_remainder());

        while let Some(step) = cursor.next() {
            match step {
                Step::Read(DeviceRead::Control(out)) => out.set(self.control),
                Step::Read(DeviceRead::Status(out)) => out.set(self.status),
                Step::Write(DeviceWrite::Control(input)) => self.control = input.get(),
            }
        }
    }
}

fn main() -> Result<(), RequestError> {
    let mut device = Device {
        control: u16::from_ne_bytes([0x11, 0x22]),
        status: u16::from_ne_bytes([0x33, 0x44]),
    };
    device.emulate(Request::write(1usize, &[0xaa, 0xbb])?);

    let mut dst = [0; 4];
    device.emulate(Request::read(0usize, &mut dst)?);
    assert_eq!(dst, [0x11, 0xaa, 0x33, 0x44]);
    Ok(())
}
```

The write yields two steps. Boreah asks for the current control value,
replaces its second byte with `0xaa` and supplies the merged value to the
write arm. It ignores `0xbb` automatically. There is no `DeviceWrite::Status`
variant. The four-byte read then visits both read arms in address order.

The bus guarantees that requests fit within the block. The assertion
checks that guarantee before any device effects. Crossing a register
boundary inside the block is fine. A bus that allows requests to cross
a block boundary can [forward the remainder](#retrieving-the-remainder).

Here the layout struct also holds the device state. By default, the
handler reads and writes those values itself. [Backed mode](#backed-mode)
can automate both operations for stored fields.

A larger emulator can keep its state separately and dispatch to methods
taking `DeviceRead<'_>` and `DeviceWrite<'_>`. The defaults use `usize`
offsets, slices, inline scratch and automatic padding. A bus using `u16`
offsets can use `Request<'_, u16>`, `DeviceRead<'_, u16>` and
`DeviceWrite<'_, u16>` without naming the backing types.

See [field declarations](#field-handling) for larger maps and the
[request loop](#from-request-to-steps) for optional coverage and padding
steps. Implementation details begin with [cursor mechanics](#cursor-mechanics).

## Terminology and scope

**A byte is the smallest addressable unit in Boreah.** Every offset, length,
width, range and coverage position counts whole bytes. Ranges are half-open.
A request may begin at any byte, including inside a field. Bit fields,
sub-byte accesses, bit masks and bitwise register operations are outside
the crate's scope. Device code can interpret the values it receives.

**Read and write always describe the operation requested of the device.**
For a read, the device supplies bytes. For a write, it consumes bytes.
A single request can produce several steps. In particular, a guest write
can require a device read followed by a device write.

| Term | Proposed Rust spelling | Meaning |
| --- | --- | --- |
| Register block | `Regs` | Consumer's C-layout struct describing an address map. |
| Field | `RegsField::Control` | Identity of a non-padding member, independent of any request. |
| Element index | `index: usize` | Zero-based position within an explicitly indexed array. |
| Access index | `I: AccessIndex` | Sealed unsigned type (`Eq + Ord + Debug`) chosen for request offsets and lengths. |
| Block offset | `offset: I` | First byte of a request relative to this block. |
| Request buffer | `ByteBuffer` with `ByteSink` or `ByteSource` | Caller storage accepting read results or supplying write data. Slices and byte arrays are built in. |
| Request | `Request<'a, I, D, S>` | Direction (`Io::Read` or `Io::Write`), block offset, borrowed request buffer and optional coverage for one transfer. |
| Coverage | `Coverage<'a>` | Optional record of which request bytes have been handled. Position zero is the first byte of the request buffer. |
| Cursor | `RegsCursor<'a, I, D, S>`, `RegsBorrowedCursor<'a, 's, I, D, S>` | State for decomposing a request and lending one step at a time, with stack-owned or caller-borrowed scratch. |
| Step | `Step<R, W>`, `BackedStep<R, W, N>` | A manual read or write, or a notification in backed mode. Exposed variants also include padding spans. |
| Register instance | `&mut Regs` | Caller-owned register storage lent to a backed cursor for one call. Separate from the request buffer. |
| Notification | `RegsNotify::ControlWritten` | Identity and direction of a completed automatic register access, plus an element index for indexed fields. |
| Access enums | `RegsRead<'a, I, D, S>`, `RegsWrite<'a, I, D, S>` | Generated enums identifying the field and carrying its data handle for the current step. |
| Read target | `ReadTarget<'a, T, D, I, S>` | Whole-field destination. The emulator calls `set(value)` or byte operations. |
| Write source | `WriteSource<'a, T, S, I, D>` | Whole-field source. The emulator calls `get()` or byte operations. |
| Region | `ReadRegion<'a, I, D, S>`, `WriteRegion<'a, I, D, S>` | Handle for the intersecting bytes of a delegated field, with a field-relative offset and `usize` range. |
| Padding span | `ReadPadding<'a, I, D>`, `WritePadding<'a, I, S>` | Handle for contiguous padding bytes touched by the request, with a block-relative offset and `usize` range. |
| Remainder | `Option<Request<'a, I, D, S>>` | The portion of a request beyond the end of the register block. |
| Cursor scratch | `[u8; Regs::SCRATCH_SIZE]` | Reusable storage for manual whole-field operations that lend a handle to the caller. |

Use **buffer** for byte storage and **handle** for an object the emulator
uses to access that storage. A handle can refer to scratch or to the request
buffer. A **part** is the intersection of the request with one field,
indexed element or padding span. A part can require more than one step.

## Field handling

A device author describes an address map with a C-layout struct. Boreah
splits a bus request into operations in increasing address order. The caller
iterates over those operations and owns device state, control flow, error
handling and synchronization. In the default manual mode, no instance
of the layout struct is required.

Apply `#[reg_block]` to the struct. It recognizes `#[reg(...)]` on
fields without a separate import. Combine options in one attribute,
as in `#[reg(indexed, region)]`. Ordinary whole fields need no annotation.

| Field mode | Device sees | Partial write | Cursor scratch contribution |
| --- | --- | --- | --- |
| Manual whole field (default) | A whole-field handle with typed accessors where available | Read, overlay incoming bytes, then write unless zero extension is selected | Field width, or one element width if indexed |
| Backed whole field | Automatic access to the register instance, optionally followed by a notification | Merge with the stored value or zero-extend, then store once | Zero |
| Region (opt in) | A field-relative offset and the intersecting bytes | Forward the exact write once | Zero |

A child register block and a manually managed byte range use the same region
operation. The caller can start another Boreah cursor on the borrowed bytes
or process them directly. Only the child knows which of its own fields need
whole-field handling. Selection is explicit and independent of field size.

```rust
use boreah::reg_block;

#[reg_block]
#[repr(C)]
pub struct Channel {
    status: u16,
    count: u16,
}

#[reg_block]
#[repr(C)]
pub struct Regs {
    control: u32,
    #[reg(region)]
    channel: Channel,
    #[reg(region)]
    window: [u8; 4096],
}
```

Here `window` is one opaque region. Its array type supplies the extent.
There is no element indexing or implied operation per byte.

### Backed mode

Use `#[reg_block(backed)]` to load and store ordinary fields on an instance
supplied by the caller. In the [opening example](#one-write-across-two-registers),
changing `#[reg_block]` to `#[reg_block(backed)]` lets `apply` handle both
registers. The handler no longer needs the `Step` import.

```rust
impl Device {
    fn emulate(&mut self, request: Request<'_>) {
        let mut cursor = Device::access(request);
        assert!(!cursor.has_remainder());
        cursor.apply(self);
    }
}
```

The same two-byte write updates the second byte of `control` and leaves
`status` untouched. The caller may supply a working copy and decide when
to commit it. Boreah updates the supplied instance in place and never
copies the entire block implicitly.

For a mixed register file, select individual fields for manual handling
or notification.

```rust
use boreah::{reg_block, BackedStep, Request};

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
    fn emulate(&mut self, request: Request<'_>) {
        let mut cursor = QueueRegs::access(request);
        assert!(!cursor.has_remainder());

        while let Some(step) = cursor.next_with(&mut self.regs) {
            match step {
                BackedStep::Read(QueueRegsRead::Status(out)) => {
                    out.set(self.regs.status);
                }
                BackedStep::Write(QueueRegsWrite::Status(input)) => {
                    self.regs.status &= !input.get(); // Write one to clear.
                }
                BackedStep::Notify(QueueRegsNotify::ControlWritten) => {
                    self.enabled = self.regs.control & 1 != 0;
                }
                BackedStep::Notify(QueueRegsNotify::EventsRead) => {
                    self.regs.events = 0;
                }
            }
        }
    }
}
```

`address` and `length` require no match arms. A control write stores the
merged value before the handler inspects it. An events read delivers the
requested bytes before the handler clears the register. The manual status
handler sees the incoming mask and decides which bits to clear.

**Field selection.** Apply the [direction rules](#read-only-and-write-only-registers)
first. For an allowed access on a backed block, use these rules.

- Automatically handle whole fields and indexed whole elements. Require
  `Copy + RegisterValue` on each stored value type. The block itself need
  not implement either trait.
- `#[reg(manual)]` opts a field out of storage access in both directions.
  The field retains its layout and ordinary handle semantics. The cursor
  never reads or writes that member. Use this for validation, side effects
  that depend on the old value, or different read and write meanings.
- `#[reg(indexed, manual)]` applies manual handling to each element.
  For example, `sizes: [u16; 8]` then yields a handle for one `u16` and
  its element index per step. V1 defers the per-direction overrides
  `manual(read)` and `manual(write)`.
- Regions always yield manual region handles. The caller decides whether
  to delegate to a child instance. Padding follows the cursor's padding
  mode and never accesses instance bytes.
- Only manual operations appear in `Read` and `Write`. All non-padding
  fields remain in `Field`, `FIELDS` and `locate`. Reserve `read_name` and
  `write_name` for emitted access variants.

**Notifications.** Accept `#[reg(notify(read))]`, `#[reg(notify(write))]`
or `#[reg(notify(read, write))]` on automatically stored values. When the
guest direction matches, notify once after the access completes, including
a partial access or a store of the same value. An indexed
field emits one notification per intersected element in address order.
The notification identifies the operation only. It carries no previous
or current value. The handler can inspect the instance directly.

Never notify for a synthetic RMW read, an ignored write, a fixed-fill
read or padding. Reject duplicate or disabled notification directions,
`notify` on manual fields, and `manual` or `notify` on regions, padding
or blocks without `backed`.

### Packed, aligned layouts and field names

Support `#[repr(C)]`, `#[repr(C, packed)]`, `#[repr(C, packed(N))]` and
`#[repr(C, align(N))]` with packing or alignment values accepted by Rust.
`align(N)` is useful for page-aligned register blocks and strided sub-blocks
inside indexed arrays. Rust forbids combining `packed` and `align` on one
type. A packed block also cannot contain an explicitly aligned type, even
through a nested block or transparent wrapper. Preserve the representation
in every layout placement.
Require the C representation for declaration order. Bare `#[repr(packed)]`
or `#[repr(align(N))]` changes alignment but leaves the default Rust
representation in effect. See the [Rust layout rules](https://doc.rust-lang.org/reference/type-layout.html#the-alignment-modifiers).

```rust
#[reg_block]
#[repr(C, packed)]
pub struct Port {
    mode: u8,
    #[reg(name = InterruptStatus)]
    isr: u32,
    #[reg(indexed)]
    counters: [u16; 3],
}
```

`InterruptStatus` names the variant in `PortField`, `PortRead` and
`PortWrite`. The source member remains `isr`, including in
`offset_of!(Port, isr)` and the string returned by `field.name()`.
Accept `name` alongside `indexed` or `region`. Reject it on padding,
which has no variant. Diagnose collisions after applying all overrides.

Here `isr` occupies `1..5` and the three counters occupy `5..11`.
The scratch bound is four bytes. An access to `4..8` intersects the
last byte of InterruptStatus, all of Counters(0) and the first byte of
Counters(1). The same parser handles each placement. Generated code
never forms a reference to a potentially unaligned packed member. It
operates on byte slices and converts native-order values by value.
Packing an outer block preserves the internal layout of its children.

### Direction-specific names and partial writes

A register address can report status on a read and acknowledge events
on a write. Give the location a stable identity and name the two
operations independently.

```rust
#[reg_block]
#[repr(C)]
struct Events {
    #[reg(
        name = Interrupt,
        read_name = Status,
        write_name = Acknowledge,
        partial_write = "zero",
    )]
    irq: u32,
}
```

| Purpose | Generated name |
| --- | --- |
| Field identity and lookup | `EventsField::Interrupt` |
| Device supplies a value | `EventsRead::Status(target)` |
| Device consumes a value | `EventsWrite::Acknowledge(source)` |
| Original member name from `field.name()` | `"irq"` |

First resolve the field identity from `name` or the Rust identifier in
UpperCamelCase. Each access enum inherits that identity unless its own
override is present. Either override can appear alone. Both access
variants return the same identity from `field()`. Check collisions within
each enum independently. Reject all variant names on padding.

Partial writes to whole fields have two policies.

| `partial_write` | Steps for a partial write | Bytes outside the request |
| --- | --- | --- |
| `"rmw"` (default) | Read the whole field, overlay incoming bytes, write the whole field | Retain the supplied read value |
| `"zero"` | Write the whole field once | Zero |

For example, a one-byte write of `0xaa` at offset 1 of `irq` yields
one Acknowledge step with bytes `[00, aa, 00, 00]` in address order.
There is no Status step. Only the requested byte contributes to coverage.
This is useful when writing a zero leaves device state unchanged.

Names never select a policy. With the default RMW policy the two phases
use the configured read and write names. Both policies pass a complete
write through once and leave guest reads unchanged. Apply the policy
per element on indexed fields. Reject it on regions and padding, which
have no whole-field write phase.

### Read-only and write-only registers

Fields (and entire blocks) can declare directional access restrictions when
one direction has fixed automatic behavior and needs no device callback.

| Attribute | Manual access enums | Automatic behavior | Disallowed combinations |
| --- | --- | --- | --- |
| `#[reg(read_only)]` | Present in `Field` and `Read`; omitted from `Write` | Full and partial writes are ignored automatically and marked handled, with no RMW read and no `Write` step. | `write_name`, `partial_write`, `write_only`, `padding` |
| `#[reg(write_only)]` or `#[reg(write_only(fill = byte))]` | Present in `Field` and `Write`; omitted from `Read` | Reads are filled automatically with the configured byte and marked handled, with no `Read` step. Partial writes to whole fields implicitly zero-extend. | `read_name`, `partial_write = "rmw"`, `read_only`, `padding` |

Both attributes compose with `indexed` and `region` (ignoring writes to a
`read_only` region or filling reads of a `write_only` region without
delegating). Manual whole fields and indexed elements still contribute
to `SCRATCH_SIZE` for partial reads on `read_only` fields and zero-extended
partial writes on `write_only` fields. Automatically stored fields
contribute zero in either direction.

Resolve direction before validating names and partial-write policies.

1. The block defaults to read-write. Accept `#[reg_block(read_only)]`,
   `#[reg_block(write_only)]` or `#[reg_block(write_only(fill = byte))]`
   to set a default for non-padding fields.
2. An explicit field direction replaces the block default. A read-only
   block can have a write-only field and vice versa. `#[reg(read_write)]`
   is valid even on an unrestricted block. Reject duplicate or conflicting
   directions at the same level and any explicit direction on padding.
3. For a write-only field, use its explicit fill byte, then the block's
   write-only fill byte if present, then `0`. A bare `write_only` inherits
   the block's fill. The fill applies only to reads. A partial write to a
   write-only region still delegates exactly the intersecting bytes.

A device that needs to observe or log invalid writes to a
read-only register can use manual read-write handling, set `partial_write = "zero"`
to avoid spurious RMW reads, and call `ignore()` in its write handler.

### Indexed arrays and explicit padding

An explicit `#[reg(indexed)]` splits an array at element boundaries.
Combine it with `region` to delegate each intersected element separately.
`padding` opts a member out of register handling entirely. It is mutually
exclusive with both other markers.

```rust
const N: usize = 2;
type Counters = [u32; N + 1];

#[reg_block(module = bank)]
#[repr(C)]
pub struct Bank {
    mode: u8,
    #[reg(padding)]
    reserved: [u8; 2],
    #[reg(indexed)]
    counters: Counters,
    #[reg(indexed, region)]
    channels: [Channel; N],
}
```

| Declaration | One read variant | Parent scratch contribution |
| --- | --- | --- |
| `mode` | `Mode(ReadTarget<'a, u8>)` | 1 byte |
| `reserved` | None. Use the padding policy. | Zero |
| `counters` | `Counters(usize, ReadTarget<'a, u32>)` | 4 bytes |
| `channels` | `Channels(usize, ReadRegion<'a, I>)` | Zero |

Writes use the same tuple shape with a write source or write region.
The first member is a zero-based **element index** of type `usize`,
suitable for indexing the device's own array. The byte offset within a
delegated element is an `I`. An array index counts elements, while all
access coordinates still count bytes.

One array declaration generates one lookup arm and at most one access
or notification variant per direction, regardless of element count.
For a hit at block position
`pos`, let `start` be the array field offset and `stride` the element size.

```text
index         = (pos - start) / stride
element_start = start + index * stride
element_end   = element_start + stride
```

Split at `min(end, element_end)`. For an indexed whole field, run the
ordinary whole-field algorithm on just that element. Partial writes at
either edge apply the configured policy independently. For an indexed region, lend exactly
the intersecting bytes at offset `pos - element_start`. Each new element
starts at offset zero. The parent's coverage slices stay in request order.

For example, a two-byte write starting three bytes into `channels[0]`
yields `Channels(0, part)` with offset 3 and length 1, then
`Channels(1, part)` with offset 0 and length 1. Neither part can exceed
its four-byte child block. Each child decides how to handle its byte.
The same write across `counters[0]` and `counters[1]` yields two pairs
of full-width read and write steps instead.

**How to recognize an array.** The macro can parse literal array syntax
including a constant expression for its length. For an alias like
`Counters`, let the compiler resolve the field type. The library supplies
a sealed trait implemented for arrays.

```rust
impl<T, const N: usize> RegisterArray for [T; N] {
    type Element = T;
    const COUNT: usize = N;
}
```

Generate `size_of::<<Counters as RegisterArray>::Element>()` and
`<Counters as RegisterArray>::COUNT` in constant expressions. Require
positive count and element size. A non-array with `indexed` fails the
trait bound. Index only the outer dimension. An unmarked array follows
the whole-field default, and a plain `region` array stays a single span.

### Valid layouts and conditional compilation

Reject empty layouts and zero-sized members at compile time. This includes
zero-length arrays, arrays of zero-sized elements and zero-sized regions
or padding. Check sizes using unconditional const evaluation so aliases
and length expressions receive the same validation even if no cursor is
constructed. Report the offending field before deriving an inclusive
upper bound or dividing by an element stride.

A nonempty block may contain only regions or only padding. Both have
`SCRATCH_SIZE == 0`. For a padding-only block, `FIELDS` is empty,
`MAX_FIELD_SIZE == 0` and `locate` always returns `None`. Its field and
access enums have no variants or unused generic parameters. The same
empty-enum rule applies to any direction with no manual operations,
including when all fields use automatic storage. In-bounds
padding bytes follow the cursor's padding mode.

For V1, gate an entire block by placing `#[cfg(...)]` above
`#[reg_block]`. The compiler can then omit the whole declaration
and its generated API together. Defer conditional members. If the
macro receives a field-level `cfg` or `cfg_attr`, diagnose it at the
field and suggest gating separate block declarations. This keeps the
compiler's layout, enums, metadata and scratch calculations consistent.

## Choosing the access index type

Use one unsigned type `I` for the byte offsets and lengths of a request.
A device can use `Request<'_, u8>` for a small aperture and another can
use `Request<'_, u32>` for the same layout. The type belongs to the
request, so the block declaration and its static lookup stay the same.

```rust
pub trait AccessIndex: Copy + Eq + Ord + core::fmt::Debug + TryFrom<usize> + TryInto<usize> {
    fn checked_add_bytes(self, count: usize) -> Option<Self>;
    fn checked_sub(self, origin: Self) -> Option<Self>;
}
```

Seal `AccessIndex` and supply implementations for `u8`, `u16`, `u32`, `u64`
and `usize`. Including `Debug`, `Eq` and `Ord` lets step and handle `Debug`
implementations format coordinates without imposing extra bounds at call sites.
Use `usize` as the default type parameter. The argument normally selects the
type by inference. Use `2u16`, `2usize` or an explicitly typed variable for
an otherwise unconstrained integer literal.

- `Request::read(offset, dst)` and `Request::write(offset, src)` derive
  length from the slice and check that it fits `I`. For buses with a
  separate length (such as a fixed hypervisor staging buffer or custom
  non-contiguous backing larger than the transfer), offer
  `read_len(offset: I, len: I, dst)`, `write_len(offset: I, len: I, src)`,
  `from_sink_len(offset: I, len: I, dst)`, `from_source_len(offset: I, len: I, src)`
  and `new_len(offset: I, len: I, io)`. Take a checked prefix of the
  supplied storage. Bytes beyond that prefix are outside the request.
- `offset()` and `len()` on a request or region return `I`. Padding uses
  `block_offset()` and `len()` of the same type. Child requests inherit
  `I`. Typed indices travel through the cursor and the handles exposing
  those coordinates. A register's value type is independent of `I`.
- Compile-time layout constants, field metadata, `locate`, coverage indices
  and actual slice indices use `usize`. A narrow request can address a
  portion of a larger block. Keep a checked conversion boundary between
  the two domains. Never truncate offsets or lengths.

### Validating the address range

Request construction, coverage attachment (`Request::track`) and
rebasing (`Request::rebase`) return `Result<_, RequestError>`. Define a
single `#[derive(Clone, Copy, Debug, Eq, PartialEq)] pub enum RequestError`
implementing `core::fmt::Display` and `core::error::Error` with variants:
`Empty`, `ShortBuffer`, `LengthOverflow`, `AddressOverflow`,
`CoverageLengthMismatch`, `AlreadyTracked` and `RebaseUnderflow`. Sharing
one error type lets callers chain construction, tracking and rebasing
with `?` directly.

Reject an empty request, a short buffer, a length that does not fit `I` or
a last addressed byte outside `I`. For a nonempty request of `n` bytes,
check `offset.checked_add_bytes(n - 1)`. The exclusive end can be one past
the largest representable address. No arithmetic in `I` needs to produce it.

| Offset | Length | Result with `I = u8` |
| --- | --- | --- |
| 255 | 1 | Valid. Byte 255 is representable. |
| 254 | 2 | Valid. Both bytes are representable. |
| 255 | 2 | Invalid. The second byte would wrap. |
| 0 | 256 | Invalid. The length requires a wider type even though every address fits. |

These checks run before any device steps. Crossing the end of a particular
register block is valid and produces a remainder as described below.

## Generated API

Generate two access enums and a field metadata enum. For the manual
`Regs` example, with the handle types imported from Boreah,
the proposed declarations are as follows.

```rust
#[must_use]
pub enum RegsRead<'a, I: AccessIndex = usize, D: ByteSink + ?Sized = [u8], S: ByteSource + ?Sized = [u8]> {
    Control(ReadTarget<'a, u32, D, I, S>),
    Channel(ReadRegion<'a, I, D, S>),
    Window(ReadRegion<'a, I, D, S>),
}

#[must_use]
pub enum RegsWrite<'a, I: AccessIndex = usize, D: ByteSink + ?Sized = [u8], S: ByteSource + ?Sized = [u8]> {
    Control(WriteSource<'a, u32, S, I, D>),
    Channel(WriteRegion<'a, I, D, S>),
    Window(WriteRegion<'a, I, D, S>),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RegsField {
    Control,
    Channel,
    Window,
}
```

Keep `<'a, I, D, S>` on every non-empty `RegsRead` and `RegsWrite`, even
when the block declares no regions. `ReadTarget` and `WriteSource` carry
`PhantomData` for `I` and the peer buffer type at zero runtime cost so
scalar-only blocks compile without unused-parameter errors, adding or
removing `region` on a field never changes the enum's generic arity, and
`part.request()` preserves the full `Request<'_, I, D, S>` type with no
inference ambiguity even in generic child handlers. Forward field `///`
doc comments onto the corresponding field, access and notification variants.

Backed blocks also generate a non-generic `RegsNotify` enum, empty if
no notifications are requested. Append `Read` or `Written` to the resolved
field identity (including any `name` override). For example, the queue
above generates

```rust
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QueueRegsNotify {
    ControlWritten,
    EventsRead,
}
```

An indexed field such as `#[reg(indexed, notify(write))] sizes: [u16; 8]`
generates `SizesWritten(usize)` carrying the zero-based element index.
Check notification name collisions independently of the access enums.

`RegsField::Channel.offset()` and `RegsField::Channel.size()` are constant
queries returning the byte offset and full declared width. `Regs::locate(pos)`
maps any field byte back to its identity. A region has the same metadata as
any other field, regardless of how few bytes a request covers.

| Constant | Definition | Example value |
| --- | --- | --- |
| `Regs::SIZE` | `size_of::<Regs>()` including padding | 4104 |
| `Regs::MAX_FIELD_SIZE` | Largest non-padding field width | 4096 |
| `Regs::SCRATCH_SIZE` | Maximum width of a manual whole field or a single manual indexed element, or zero if none | 4 |
| `Regs::HAS_PADDING` | True when the sum of the full widths of non-padding fields is less than `SIZE` | `false` |
| `Channel::SCRATCH_SIZE` | Largest manual whole field in the child | 2 |

Layout measurements use `usize`. A fully backed block has
`SCRATCH_SIZE == 0`, even with notifications. In the mixed queue example,
`QueueRegs::SCRATCH_SIZE == 2` because only `status` needs a manual handle.
The eight-byte `address` still counts toward `MAX_FIELD_SIZE`.

Each nested cursor has its own scratch. The sum of their bounds measures
the cursor scratch for an active chain. Local conversion buffers used by
[automatic loads and stores](#automatic-loads-and-stores) can also consume
stack space. Borrowing scratch externally does not move those buffers.

### Field metadata

Generate the layout queries below as `const fn`. Metadata uses
declaration order and describes the entire declared field. An indexed
array has one field identity, even when it yields many steps.

| Query | Result |
| --- | --- |
| `Bank::FIELDS` | Static slice of `bank::Field` values Mode, Counters and Channels in order. |
| `field.name()` | Original Rust field name, such as `"counters"`. |
| `field.offset()`, `field.size()` | Start and full declared size in bytes. |
| `field.range()` | Half-open block-relative byte range. |
| `Bank::locate(pos)` | `Some(field)` for any byte of that field, `None` in padding or past the block. |
| `read.field()`, `write.field()` | Identity from either access enum, without consuming its handle. |
| `read.index()`, `write.index()` | `Some(index)` for an indexed element, otherwise `None`. |
| `notify.field()` | `pub const fn field(self) -> RegsField` returns the same field identity for read and write notifications. |
| `notify.index()` | `pub const fn index(self) -> Option<usize>` returns `Some(index)` for an indexed element, otherwise `None`. |

`RegsNotify` is `Copy`, so tracing code can call both queries on the same
notification. For the indexed `sizes` declaration above, `SizesWritten(3)`
identifies the `Sizes` field and reports `Some(3)`.

Explicit and implicit padding have no field identity. Omit them from
`FIELDS`, the access and notification enums and both field-size maxima. They still
contribute to the block layout. `FIELDS` is a compile-time convenience
for enumeration. Dispatch never scans it.

### Debug output

Implement `core::fmt::Debug` for generated field identities, access enums,
steps and their handles. Report the direction and variant, plus the field
width or the region's index, offset and length as applicable. Padding
uses a block-relative offset. Example output is illustrative.

```text
Write(Control, width=4)
Read(Channels, index=1, offset=3, length=1)
ReadPadding(offset=24, length=8)
```

Format metadata only. Formatting must never call the backing store, read
scratch, advance a cursor or affect coverage. Avoid requiring `Debug` on
the register value type or the backing type. Use manual implementations
where deriving would impose those bounds or print stored data.

### Namespaces and layout placement

By default keep the struct and its existing paths intact, and emit prefixed
siblings such as `BankRead`. Request a module to group generated names.
The proposed `layout` option controls what happens to the input struct.

| Attribute arguments | Layout available to the consumer | Access entry point |
| --- | --- | --- |
| None | `Bank` | `Bank::access` |
| `module = bank` | `Bank` stays in the original scope | `Bank::access` or `bank::Block::access` |
| `module = bank, layout = "private"` | Only the opaque `bank::Block` | `bank::Block::access` |

The default placement is `layout = "keep"`. For `private` without an explicit
module name, derive the snake_case module name from the input identifier.
Private mode removes the original type path. Handwritten implementations
must use the new wrapper path. Defer `layout = "move"` and diagnose it in
V1. Moving a declaration into a child module can silently change the type
named by `super::Counter` and therefore the register offsets.

Use `layout = "keep"` (the default) for backed blocks, with or without
a module. V1 diagnoses `backed` with `layout = "private"` because the
opaque wrapper exposes no way to construct or inspect the register instance.

In module mode the generated names are `bank::Read`, `bank::Write`,
`bank::Field`, `bank::Cursor`, `bank::BorrowedCursor`, `bank::Step` and
`bank::ExposedStep`. In `keep` mode with a module, `bank::Block`
is a re-export of the layout type. In `private` mode the macro keeps the
private C layout in the original declaration scope and wraps it in a
`#[repr(transparent)]` type inside the generated module. A simplified
expansion follows.

```rust
#[doc(hidden)]
#[allow(dead_code)]
#[repr(C)]
struct __BankLayout {
    // Original layout members, including padding, resolved in declaration scope.
}

pub mod bank {
    #[repr(transparent)]
    pub struct Block {
        inner: super::__BankLayout,
    }

    // Generate the public constants and access methods on Block.
    // Compute field offsets using super::__BankLayout.
}
```

A [transparent wrapper](https://doc.rust-lang.org/reference/type-layout.html#the-transparent-representation)
preserves size and alignment. A parent can use
`#[reg(indexed, region)] banks: [bank::Block; 4]` in either module
mode without constructing a layout value. The private `inner` field keeps
the layout out of the wrapper's public interface. `__BankLayout` is an
illustrative internal name chosen by the macro. Consumer code and tests
must not depend on its spelling or accessibility from the declaring module.
External consumers see the opaque wrapper, metadata and access enums.
Derives on the hidden layout do not automatically apply to the wrapper.

**Name overrides.** Allow `#[reg_block(module = bank, read = Fetch,
write = Store)]`. The same overrides work without a module. Proposed keys
are `read`, `write`, `field`, `cursor`, `borrowed_cursor`, `step` and
`exposed_step`. Backed blocks add `notify` for `BankNotify` or
`bank::Notify`. The `cursor` and `borrowed_cursor` keys name the two
scratch storage forms. For either form, let Rust infer the cursor type
returned by `.expose_padding()`. V1 generates no additional cursor names
or override keys for that mode. `exposed_step` names its step alias.

Convert member names to UpperCamelCase for variants unless
a field specifies `name`. Diagnose duplicate options, generated name
collisions and variant collisions. Account for the name `Block` when the
input struct itself is named `Block`. Reuse its name when a public alias
would be redundant and give the private layout a fresh internal name.

**Visibility and paths.** Give sibling types or the generated module the
input struct's visibility. Both placements resolve field types and array
lengths in their original declaration scope. Preserve those resolutions
in generated code too, for example with declaration-site type aliases
referenced from the child module. Module modes require module-level items
because a nested `mod` cannot reach enclosing function locals via `super::`.

Manual whole-field values (including indexed elements) appear in the public
payloads of `Read` and `Write`. Their types must be at least as visible as
the access enums for `-D warnings` to pass. Keep Rust's `private_interfaces`
diagnostics enabled. Automatically stored values, regions and padding
do not expose their types through those payloads and can remain private.

## Request buffer backing

The caller supplies storage. Boreah asks that storage to copy bytes at
specific offsets. A guest **write** supplies a `ByteSource`. A guest
**read** supplies a `ByteSink`. A backing type can implement either
capability or both. Neither trait requires a contiguous memory
mapping or access to an underlying pointer.

```rust
pub trait ByteBuffer {
    fn len(&self) -> usize;
    fn is_empty(&self) -> bool { self.len() == 0 }
}

pub trait ByteSource: ByteBuffer {
    fn read_at(&self, offset: usize, dst: &mut [u8]);
}

pub trait ByteSink: ByteBuffer {
    fn write_at(&mut self, offset: usize, src: &[u8]);
}
```

**Backing operations are infallible.** The length stays stable for the
request. Offsets count bytes from the start of the backing storage.
Boreah validates each view and calls the backing only with ranges inside
`0..len()`. Each call transfers the entire supplied slice. A zero-length
copy at a valid boundary is a no-op.

A custom backing must guarantee these operations for the duration of
the borrow. If an external resource can fail, the consumer must resolve
that outside this interface, for example by staging bytes before or after
emulation. A safe trait implementation must uphold memory safety even
when called directly with an invalid range.

### One buffer can support both directions

Use `B: ByteSource + ByteSink + ?Sized` when an adapter needs to use the
same storage in both directions. The shared `ByteBuffer` trait defines
`len()` once. A caller can use `buf.len()` without qualifying the trait. An individual request takes only the borrow its direction
requires.

For a manual partial RMW write, the read and write phases refer to the
**register**. The request buffer supplies only the incoming bytes.
For example, given a one-byte write of `aa` at field offset 1, in
address order the operations are as follows.

| Phase | Data flow | Scratch bytes |
| --- | --- | --- |
| Read | The emulator supplies the current field through `ReadTarget::set`. | `11 22 33 44` |
| Modify | Boreah copies the source byte with `src.read_at(0, &mut scratch[1..2])`. | `11 aa 33 44` |
| Write | The emulator takes the merged field through `WriteSource::get`. | `11 aa 33 44` |

Scratch serves as the destination of the first phase and the source
of the last. The original request buffer stays immutable throughout.
A source-only implementation can therefore support the full RMW sequence.

### Built-in and custom storage

Implement all three traits for `[u8]` and `[u8; N]` for every array length.
Keep the common constructors `Request::read(offset, &mut dst)` and
`Request::write(offset, &src)` slice-based so arrays coerce to slices
and the array length does not change the generated handler signatures.
The full request type is `Request<'a, I = usize, D: ?Sized = [u8], S: ?Sized = [u8]>`,
where `D` implements `ByteSink` and `S` implements `ByteSource`. Use static
dispatch. Define the constructors on these specific request types, with
the same specialization for each `_len` form.

| Constructors | Implement on | Inferred from the buffer |
| --- | --- | --- |
| `read`, `write` | `Request<'a, I, [u8], [u8]>` | Both backing types are fixed. |
| `from_sink` | `Request<'a, I, D, [u8]>` | Destination `D` only. |
| `from_source` | `Request<'a, I, [u8], S>` | Source `S` only. |
| `new` | `Request<'a, I, D, S>` | The active backing type. The other comes from the expected request type or an explicit annotation. |

For a single custom backing, the convenience constructors work without
type annotations. Fixing the unused type on the implementation avoids
leaving an unconstrained type parameter at the call site.

```rust
let read = Request::from_sink(offset, &mut destination)?;
let write = Request::from_source(offset, &source)?;
```

Use `Io` when an adapter needs one concrete request type in both
directions. A typed binding or a handler signature supplies the pair
of backing types even when only one appears in the chosen variant.

```rust
pub enum Io<'a, D: ?Sized = [u8], S: ?Sized = [u8]> {
    Read(&'a mut D),
    Write(&'a S),
}

let read: Request<'_, u16, D, S> = Request::new(offset, Io::Read(&mut destination))?;
let write: Request<'_, u16, D, S> = Request::new_len(offset, len, Io::Write(&source))?;
```

RMW read steps and delegated child requests from `part.request()` preserve
both backing types. A source-only backing works with `from_source` because
the RMW read obtains the old value from the device and never accesses `D`.

For custom backings whose total buffer exceeds the transfer length (such
as a fixed-size hypervisor staging buffer or a non-contiguous memory
descriptor paired with an explicit access size), `from_sink_len`,
`from_source_len` and `new_len` validate `len <= backing.len()` and bound
the logical view without requiring the caller to write a custom slicing
wrapper.

### Views and coverage

Represent a logical buffer view by a borrow, a starting byte index in
the backing storage and a length. Keep coverage as an optional separate
borrow. Validate each subrange against its **parent view** and add its
start to the backing index with checked arithmetic. The same rule applies
to regions, child requests and remainders. Rebinding the block offset
does not move the bytes or reset coverage.

For example, a request at block offset 40 backed by storage starting at
index 0 can delegate request bytes `2..6` to a child at child offset 0.
For a write, consuming the child's second byte calls `read_at` on backing
index 3 and covers request byte 3. No child allocation, full-region copy or mutable
alias is needed. Consume the parent cursor to return a remainder or
reborrow it temporarily to lend a child view.

Generic handles offer exact byte-copy operations. Only handles backed by
contiguous storage expose direct `bytes()` or `bytes_mut()` access.
Caller-supplied scratch stays an ordinary fixed-size byte array. Custom
storage cannot increase the compile-time scratch bound.

### Validation and transfer

Validate the offset, requested length, available bytes and optional
coverage length at setup. A malformed request produces no steps and
causes no backing transfer. A valid request that extends past the block
still has the usual remainder.

All request backings use the same cursor, typed access, copy and fill APIs.
The cursor returns `Option` to indicate whether another step is available.
No backing error type or alternate cursor loop is needed. Device-level
errors remain under the consumer's control.

Fill long spans in bounded chunks when storage lacks direct slice
access. Memory use stays independent of the span length.

### Buffer ownership and initialization

The caller initializes every data buffer it supplies. A write source
contains the incoming bytes. A read destination starts with whatever
contents the caller wants to retain for unhandled bytes. Boreah does
not prefill the destination. An explicit padding policy still applies to
padding spans.

The proposed convenience constructor `Regs::access(request)` returns
`RegsCursor`, which owns an initialized `[u8; Regs::SCRATCH_SIZE]` buffer
inline. A caller that manages scratch externally can instead call
`Regs::access_with_scratch(request, &mut scratch)`, which returns a
distinct borrowed-scratch cursor (`RegsBorrowedCursor`, or the same cursor
parameterized over scratch storage) so borrowing scratch avoids placing an
extra `[u8; Regs::SCRATCH_SIZE]` array inside the cursor on the stack.

```rust
let mut scratch = [0u8; Regs::SCRATCH_SIZE];
let mut cursor = Regs::access_with_scratch(request, &mut scratch);
```

The initial value is up to the caller. Boreah performs no blanket
clearing between fields or requests. Zero extension initializes only
the active span for the current partial write. The caller
can reuse the array after the cursor releases it and is responsible for
any desired clearing. Its contents after use are unspecified. Both
cursor types expose the same iteration, padding, coverage and remainder
methods, as well as the same steps and handles.

## From request to steps

A validated request can be passed to any block. `Regs::access(request)`
splits it at the block boundary and returns a cursor. Both read and write
requests are untracked by default.

Manual blocks use two step types so callers using automatic padding
can match only the read and write arms.

```rust
#[must_use]
pub enum Step<R, W> {
    Read(R),
    Write(W),
}

#[must_use]
pub enum ExposedStep<'a, R, W, I: AccessIndex = usize,
                     D: ByteSink + ?Sized = [u8], S: ByteSource + ?Sized = [u8]> {
    Read(R),
    Write(W),
    ReadPadding(ReadPadding<'a, I, D>),
    WritePadding(WritePadding<'a, I, S>),
}
```

By default, the manual cursor fills padding reads with `0`, ignores padding
writes and yields `Step<R, W>`. Both `.with_padding_fill(self, byte)`
and `.expose_padding(self)` are consuming builder methods intended for
pre-iteration setup (with a `debug_assert!` that iteration has not started).
`.expose_padding(self)` returns a distinct cursor type yielding `ExposedStep`.

**Drive the cursor until `next()` or [`next_with()`](#driving-a-backed-cursor)
returns `None`.** Each call processes automatic spans in address order
until it reaches a step to yield or the end of the in-block prefix.
This includes automatic padding, writes to
`read_only` fields, reads of `write_only` fields and automatic storage
accesses. If the entire prefix needs no steps, the first call performs
all transfers, fills, ignores and coverage updates before returning
`None`. In the [two-register example](#one-write-across-two-registers),
the call after the Control write handles the ignored Status byte.

Construction, configuration and queries such as `all_handled()` do not
advance the cursor. Stopping early leaves unvisited spans untouched,
even when the cursor is dropped or consumed by `into_remainder()`.

The caller can opt in to byte coverage and exposed padding independently.
This example enables both.

```rust
let src = [0xaa, 0xbb, 1, 2, 3, 4, 5, 6];
let mut flags = [false; 8];
let mut coverage = Coverage::new(&mut flags);
let request = Request::write(2u16, &src)?.track(&mut coverage)?;

let mut cursor = Regs::access(request).expose_padding();
assert!(!cursor.has_remainder());
while let Some(step) = cursor.next() {
    match step {
        ExposedStep::Read(reg) => device.read(reg),
        ExposedStep::Write(reg) => device.write(reg),
        ExposedStep::ReadPadding(dst) => dst.fill(0xff),
        ExposedStep::WritePadding(src) => src.ignore(),
    }
}
debug_assert!(cursor.all_handled());
```

For the default automatic-padding mode, omit `.expose_padding()` and match
only `Step::Read(reg)` and `Step::Write(reg)`. For an untracked transfer,
omit the flags and coverage and construct
`let request = Request::write(2u16, &src)?;`. The same loop and assertions
work in either mode.

For this block generated type aliases keep the cursor signatures short.

```rust
pub type RegsStep<'a, I = usize, D = [u8], S = [u8]> =
    Step<RegsRead<'a, I, D, S>, RegsWrite<'a, I, D, S>>;

pub type RegsExposedStep<'a, I = usize, D = [u8], S = [u8]> =
    ExposedStep<'a, RegsRead<'a, I, D, S>, RegsWrite<'a, I, D, S>, I, D, S>;
```

For an empty direction, name its unparameterized access enum in both
aliases. When both enums are empty (a padding-only block), emit
`pub type RegsStep = Step<RegsRead, RegsWrite>;` and return
`Option<RegsStep>` from the default cursor. The exposed alias retains
all parameters because its padding handles use them.

For manual blocks with at least one non-padding field, `next(&mut self)`
returns `Option<RegsStep<'_, I, D, S>>` (or
`Option<RegsExposedStep<'_, I, D, S>>` in exposed-padding mode) for any
backing. Each step borrows the cursor until the caller releases the step.
A standard `Iterator` has a fixed item type and cannot express this borrow
of reusable internal scratch. Use an inherent `next` method and a
`while let` loop.

The example's `?` operators handle setup only. The device methods are
ordinary consumer functions. No generated handler trait or device error
type is required. The caller can match inline, continue, break or propagate
an error using its own control flow.

### Driving a backed cursor

Backed blocks use the same constructors, scratch choices, padding builders,
coverage queries and remainder methods. Their cursors offer `next_with`
in place of `next`. For the queue example the default step type and
method signature are

```rust
#[must_use]
pub enum BackedStep<R, W, N> {
    Read(R),
    Write(W),
    Notify(N),
}

pub type QueueRegsStep<'a, I = usize, D = [u8], S = [u8]> =
    BackedStep<QueueRegsRead<'a, I, D, S>, QueueRegsWrite<'a, I, D, S>, QueueRegsNotify>;

// On either scratch form of the queue cursor.
pub fn next_with<'step>(
    &'step mut self,
    regs: &mut QueueRegs,
) -> Option<QueueRegsStep<'step, I, D, S>>;
```

The step lifetime comes from the cursor alone. Generated code must finish
using `regs` before returning, so the caller can inspect or mutate the
instance and call methods on the enclosing device while handling a step.
Supply the same logical register file on each call. The cursor retains
neither a reference to the instance nor a snapshot of it.

Stop at each requested notification, after committing the transfer and
marking its requested bytes handled. Resume with the next part on the next
call. Changes made by the handler are visible to subsequent parts of the
same request. Dropping a notification leaves the completed access intact.
Stopping early abandons any later parts.

With `.expose_padding()`, the generated exposed step alias uses
`ExposedBackedStep<'a, R, W, N, I, D, S>`. It adds `ReadPadding` and
`WritePadding` with the same payloads as `ExposedStep`. Both backed step
types are `#[must_use]` and follow the same metadata-only debug rules.
When both access enums are empty, the default alias is simply
`BackedStep<RegsRead, RegsWrite, RegsNotify>` without generics, even if
notifications are enabled. The exposed alias still takes all parameters.

**Fully automatic blocks.** Generate `apply(&mut self, regs: &mut Regs)`
only on backed cursors with automatic padding and empty `Read`, `Write`
and `Notify` enums. It drives the remaining in-block prefix to completion,
returns `()` and leaves the cursor available for coverage and remainder
queries. It cannot silently discard a manual step or notification.
Availability depends on the block and cursor mode, independent of the
current request. Check containment before `apply` when the device requires it.

### Retrieving the remainder

The cursor yields steps only for the prefix inside `0..Regs::SIZE`.
The rest is a single contiguous suffix called the **remainder**. It is
independent of field handling and the padding policy.

```rust
// Methods on RegsCursor<'a, I, D, S>
pub fn has_remainder(&self) -> bool;
#[must_use]
pub fn into_remainder(self) -> Option<Request<'a, I, D, S>>;
```

Request construction validates the address range for the index type.
Only the cursor knows whether the request fits this particular block.
Choose how to handle the boundary before calling `next()`, `next_with()`
or `apply()`.

- When the caller guarantees containment, use `assert!(!cursor.has_remainder())`
  as in the [two-register example](#one-write-across-two-registers). A failure
  indicates a routing bug.
- When a guest can request a crossing transfer and the bus requires a
  single mapping, check `cursor.has_remainder()` and return a bus error
  before any device side effects.
- When the bus allows splitting, process the prefix and then consume the
  cursor with `into_remainder()` to forward the suffix as another request.

`#[must_use]` warns about ignoring the result of `into_remainder()`.
Dropping the cursor without calling it discards any suffix.

| Block size | Offset | Length | In-block range | Remainder offset and length |
| --- | --- | --- | --- | --- |
| 8 | 6 | 2 | `6..8` | None |
| 8 | 6 | 4 | `6..8` | 8, 2 |
| 8 | 8 | 2 | None | 8, 2 |
| 8 | 10 | 2 | None | 10, 2 |

Offsets in this table are relative to the original block. The suffix keeps
its original direction, index type, exact buffer view and corresponding
coverage flags. Its bytes are untouched by this cursor. The bus uses
`request.rebase(origin)` to subtract the next mapping's base with a
checked operation. For a mapping starting at 8, an offset of 10 becomes 2.

**Filling a read across two pages.** The first page holds eight bytes of
data. The adjacent page is reserved and reads as `0xff`. A four-byte read
at offset 6 takes two bytes from each page. The bus passes only the
remainder to the second cursor, so its fill leaves the first two bytes
of the destination intact.

```rust
#[reg_block]
#[repr(C)]
struct Page {
    bytes: [u8; 8],
}

let mut dst = [0; 4];
let mut flags = [false; 4];
let mut coverage = Coverage::new(&mut flags);
let request = Request::read(6usize, &mut dst)?.track(&mut coverage)?;

let mut cursor = Page::access(request);
while let Some(Step::Read(PageRead::Bytes(out))) = cursor.next() {
    out.set(*b"ABCDEFGH");
}

if let Some(rest) = cursor.into_remainder() {
    let mut reserved = Page::access(rest.rebase(Page::SIZE)?);
    assert!(!reserved.has_remainder());
    while let Some(Step::Read(reg)) = reserved.next() {
        reg.fill(0xff);
    }
}

assert_eq!(dst, [b'G', b'H', 0xff, 0xff]);
assert!(coverage.all_handled());
```

Both loops can match only reads because the bus constructed a read
request. Rebasing changes the suffix offset from 8 to 0. Its destination
and coverage still refer to positions `2..4` in the original request.

The remainder is fixed at cursor construction. Breaking the loop early
does not turn unvisited in-block bytes into a remainder. Skipped fields
also stay in the original prefix. Use coverage to detect omissions.

**Delegated blocks.** A region declared as `channel: Channel` and each
indexed region in `channels: [Channel; N]` have extent `Channel::SIZE`. For each child request,
`child_offset + child_len <= Channel::SIZE` in mathematical byte counts.
The parent clips the request to that field before rebasing it. A child
handler can therefore assert containment before entering its loop.

```rust
assert!(!child_cursor.has_remainder());
```

This assertion works with tracking disabled. It checks the extent of the
request independently of whether the emulator handled every child step.
A manually delegated region with a different extent has no such guarantee.

### Whole-field handles

The access enum names the field. Its handle determines the direction
of data flow, including during the read phase of a partial write.

```rust
RegsRead::Control(out) => out.set(self.control),
RegsWrite::Control(input) => self.control = input.get(),
```

These arms belong in the respective read and write matches. Both handles
hide whether the backing storage is a request buffer or temporary scratch.
Their public contract is a full field of `size_of::<T>()` bytes.

- Gate `ReadTarget::set(self, value: T)` and `WriteSource::get(self) -> T`
  on a public, safe `RegisterValue` trait:

  ```rust
  pub trait RegisterValue: Sized {
      /// Sealed byte-array type (`[u8; N]`) matching `size_of::<Self>()`.
      type Bytes: ByteArray;
      fn from_bytes(bytes: Self::Bytes) -> Self;
      fn to_bytes(self) -> Self::Bytes;
  }
  ```

  Seal `ByteArray`. Its only implementations are `[u8; N]` for every `N`.
  Require `AsRef<[u8]> + AsMut<[u8]>` and provide `fn zeroed() -> Self`
  returning `[0; N]`. This gives `get()` initialized storage to fill and
  `set()` a slice of the encoded bytes. In both typed methods use an
  inline const assertion that `size_of::<T>() == size_of::<T::Bytes>()`.
  Check it when the method is instantiated for the concrete value type.
  Byte-only access requires neither the trait nor this assertion.

  Both conversions operate on address-order bytes and must never panic.
  `from_bytes` must accept every bit pattern, including the result of an
  arbitrary partial write. Require `T::from_bytes(bytes).to_bytes() == bytes`
  so an RMW round trip preserves untouched bits. A device that rejects
  reserved encodings can validate a raw integer or use `copy_to` and
  validate the bytes in its handler. These are behavioral requirements
  on implementations. The width check alone cannot enforce them.

  Supply built-in implementations for standard fixed-width integers
  (`u8`..`u128`, `i8`..`i128`, using native byte order `from_ne_bytes` /
  `to_ne_bytes`) and `[u8; N]` (so unmarked fixed byte-array whole fields
  get typed `get() -> [u8; N]` / `set([u8; N])`). Consumers can implement
  `RegisterValue` for their own register newtypes, bitfield wrappers or
  `#[repr(transparent)]` explicit-endian wrappers (such as `Be<u32>` /
  `Be<u64>`) without `unsafe`. Taking the handle by value prevents a second
  use.
- Supply exact-width byte operations as well (`put_bytes(self, src)` accepts
  a full-width slice and `copy_to(self, dst)` fills one, plus
  `width(&self) -> usize` for untyped callers) without requiring
  `RegisterValue`, so any positive-sized field can participate through
  bytes alone. Taking `self` by value on `get`, `set`, `put_bytes`,
  `copy_to`, `fill` and `ignore` enforces single use at compile time. Mark
  `Step`, `ExposedStep`, `RegsRead`, `RegsWrite` and all six handle types
  `#[must_use]` for diagnostics on discarded expressions. An empty match
  arm such as `RegsRead::Control(_) => {}` can still discard the handle
  silently. Enable coverage to detect skipped bytes. Guest inputs are
  validated fallibly at `Request` construction. Passing a caller slice
  of the wrong length to `put_bytes` or `copy_to` is a caller contract
  violation and panics (like `slice::copy_from_slice`), keeping the step
  loop infallible.
- Keep conversions in `RegisterValue`. Built-in integer implementations use
  native byte order initially; a later byte-order setting can select a
  different conversion there, and `#[repr(transparent)]` wrappers already
  allow per-field explicit endianness in V1. Lookup, slicing, overlay and
  delegation always use increasing address order.
- A field width alone cannot establish that arbitrary bytes form a valid Rust value.
  Offer typed access only through safe conversions. Never cast caller bytes
  to a field reference or copy a Rust object's uninitialized padding.

### Intentional handling

Use the same operations on whole fields, regions, exposed padding and the
generated access enums themselves.

- `source.ignore()` consumes a write handle and acknowledges the requested
  bytes without applying them to the device. It needs no value conversion.
- `target.fill(byte)` completes a read with the repeated byte. A whole-field
  target supplies the full value, so this also works during an RMW read.
  A region or padding target fills only the requested span.
- The runtime methods `RegsRead::fill(self, byte: u8)` and
  `RegsWrite::ignore(self)` forward to the active handle. A catch-all
  arm can use them across fields of different widths and regions while
  preserving coverage tracking.
- Dropping an unused handle leaves the bytes uncovered. A skipped RMW read
  suppresses the dependent write.

```rust
// Individual field arms or wildcard/grouped arms:
RegsWrite::Control(source) => source.ignore(),
RegsRead::Control(target) => target.fill(0),
other => other.fill(0), // on RegsRead across mixed field widths
// Ignore every emitted write in a read-write block:
Step::Write(reg) => reg.ignore(),
```

Ignoring the final write of an RMW acknowledges only the guest's requested
bytes. The earlier device read has already happened. To avoid that read,
select zero extension or delegate the field as a region. Ignoring a write
never undoes earlier effects or guarantees that the input was never copied.

### Delegating and handling regions

A region provides `offset()` relative to the start of that field and
`len()` equal to the intersection length, both typed as `I`. Because every
region lies inside the layout struct, its field-relative coordinates are
guaranteed to fit in `usize`; regions also expose `range() -> Range<usize>`
(and `offset_usize()` / `len_usize()`) for direct slice indexing regardless
of `I`. A read region lends a mutable destination. A write region lends a
shared source. Both are exact buffer views, including for a request
covering the entire region. The parent does no widening, read-modify-write
(RMW), conversion or staging.

For example, a consumer using any `I` (such as `u16` or `u32`) can delegate
one write and handle another directly:

```rust
match reg {
    RegsWrite::Control(input) => self.control = input.get(),
    RegsWrite::Channel(mut part) => {
        self.channel.emulate(part.request());
        debug_assert!(part.all_handled());
    }
    RegsWrite::Window(part) => {
        let range = part.range();
        part.copy_to(&mut self.window[range]);
    }
}
```

The consumer's `emulate` method can open `Channel::access(request)` and
drive the child cursor. `part.request()` takes `&mut self` to reborrow the
buffer view and any coverage (so `part.all_handled()` can be queried
afterward), preserves direction and both buffer types `D` and `S`, and sets
the child block offset to `part.offset()`. The same operation works on
read regions. Whole-span operations on regions and padding (`copy_to`,
`put_bytes`, `fill`, `ignore`) take `self` by value to prevent accidental
double-handling (panicking on a caller length mismatch like
`slice::copy_from_slice`), while `bytes_mut()` and `mark_handled(range)`
take `&mut self` for incremental manual processing.

### Handling padding separately

Treat a member marked `#[reg(padding)]` exactly like implicit
alignment padding. Preserve its declaration in the C layout but omit
its lookup arm. Coalesce adjacent explicit and implicit padding. Report
the first requested byte of the combined span, even when the access
begins partway through it. For example, with four-byte `u32` alignment,
`Bank` has explicit padding at `1..3` and an alignment byte at `3..4`.
Reading `2..5` with exposed padding yields one padding read at block
offset 2 of length 2, followed by a read of `Counters(0, target)`.

Padding belongs to the block. It has no entry in `RegsField`, `RegsRead`
or `RegsWrite`. The caller chooses whether to handle padding automatically
or expose it as steps when configuring the cursor. The table shows
manual cursor types. [Backed cursors](#driving-a-backed-cursor) use the
same modes with their corresponding notification-capable steps.

| Mode | Step type | Padding read | Padding write |
| --- | --- | --- | --- |
| Default / `.with_padding_fill(byte)` | `Step<R, W>` | Fill the destination with `byte` (default `0`). | Ignore the source. |
| `.expose_padding()` | `ExposedStep<'a, R, W, I, D, S>` | Yield `ExposedStep::ReadPadding`. | Yield `ExposedStep::WritePadding`. |

Automatic handling yields no padding steps and requires no padding match
arms. Because `Regs::HAS_PADDING` is known at compile time,
the cursor can elide padding branches for padding-free structs, and tests
or assertions can verify whether a layout contains padding (and that
exposed padding handlers are never reached on a padding-free struct, or
that padding handling runs when padding is present).

Both padding handles expose `block_offset()` and `len()` as `I`, plus
`block_range() -> Range<usize>`, for the exact intersection. The offset is
relative to the block whose cursor yielded the step, including inside a
delegated child. A read target can be filled with `fill(byte)` or supplied
with `put_bytes`. A write source supports `copy_to` and explicit `ignore()`.
These operations mark the span handled. Raw byte access follows the same
acknowledgment rules as a region. Padding uses no field scratch and never
initiates RMW.

For example, assume a block with `mode: u8` at offset 0 and `data: u32`
at offset 4. With `.expose_padding()`, a read of `0..5` yields a Mode read,
one padding read at offset 1 of length 3, then a Data read. A write of
`2..5` yields a padding write at offset 2 of length 2, then the Data read
and write needed to update its first byte.

## Worked examples

Assume Control occupies `0..4`, Channel `4..8` and Window `8..4104`.
All byte sequences below are in address order, independent of host byte order.

A guest writes eight bytes at offset 2. Control previously contained
`[11, 22, 33, 44]` in hexadecimal. The input is `[aa, bb, 01, 02, 03, 04, 05, 06]`.

| Step | Parent operation | Bytes |
| --- | --- | --- |
| 1 | `Read(Control(out))` | Emulator supplies all four old bytes. |
| 2 | `Write(Control(input))` | Emulator receives `[11, 22, aa, bb]`. |
| 3 | `Write(Channel(part))` | Offset 0, input `2..6`. The child can yield two full `u16` writes. |
| 4 | `Write(Window(part))` | Offset 0, input `6..8`. The emulator handles two bytes. |

A separate two-byte write at block offset 5 produces **one** parent
Channel write at relative offset 1. The child sees a partial Status write
and a partial Count write. Each triggers its own RMW inside the child.
The parent never reads Channel. A 512-byte read starting at block offset
40 produces one Window read at offset 32, borrowing exactly 512 bytes.

## Cursor mechanics

### Compile-time layout and lookup

The [attribute macro](https://doc.rust-lang.org/reference/procedural-macros.html#attribute-macros)
emits expressions for the target compiler. Compute starts with
[`offset_of!`](https://doc.rust-lang.org/std/mem/macro.offset_of.html)
and widths with `size_of::<T>()`. Summing field sizes would miss
[C alignment and trailing padding](https://doc.rust-lang.org/reference/type-layout.html#reprc-structs).
Use named constants as [range bounds](https://doc.rust-lang.org/reference/patterns.html#range-patterns).

```rust
use core::mem::{offset_of, size_of};
const C: usize = offset_of!(Regs, control);
const C_LAST: usize = C + size_of::<u32>() - 1;
const H: usize = offset_of!(Regs, channel);
const H_LAST: usize = H + size_of::<Channel>() - 1;
const W: usize = offset_of!(Regs, window);
const W_LAST: usize = W + size_of::<[u8; 4096]>() - 1;

match pos {
    C..=C_LAST => Some(RegsField::Control),
    H..=H_LAST => Some(RegsField::Channel),
    W..=W_LAST => Some(RegsField::Window),
    _ => None,
}
```

Emit one arm per non-padding field, including one per indexed array.
Inclusive patterns in this private match avoid a
`non_contiguous_range_endpoints` warning for legitimate single-byte
gaps. The public range API and slicing arithmetic remain half-open.
Require non-generic named-field C-layout structs and positive field
sizes. Diagnose zero widths before computing inclusive bounds.

### Constant evaluation and performance

Separate the pure calculation of the next part from lending buffers
and updating the cursor. Use the same calculation for constant inputs
in tests and for runtime requests.

| Stage | Implementation |
| --- | --- |
| Layout | Emit constants for offsets, widths, bounds, element strides and counts, block size, field list and scratch bound. |
| Decode | Generate `const fn locate(pos: usize)` and a private `const fn part(pos: usize, remaining: usize)`. Return a field or padding span with its length, element index if applicable and local byte offset. |
| Execution | Validate typed inputs, advance through parts, lend buffer views, merge partial writes and update optional coverage at runtime. |

The private decoder returns no part for zero remaining bytes or a position
at or beyond the block end. Clip each part against the remaining length
by comparing it with the distance to the next boundary. Compute the
boundary using layout constants. A cursor retains the decoded part through
both RMW phases to avoid a second lookup.

Rust evaluates a [constant expression](https://doc.rust-lang.org/reference/const_eval.html)
in a const context. Runtime request addresses still require runtime
dispatch. Keep the decode path small enough to inline and examine
optimized output for representative maps. The compiler chooses the
lowering of the match. Measure performance with runtime offsets as well
as known offsets to avoid timing a constant-folded result.

Device-specific expectations about offsets and total size belong in
consumer tests. The macro checks its own input constraints and derives
the layout exclusively from Rust types.

### Splitting a request

First split the request into the in-block prefix and the remainder.
Let `n` be the validated request length in `usize`. If the unsigned offset
cannot convert to `usize`, it exceeds every possible block offset on this
target. In that case the whole request is the remainder. Otherwise, with
`base` equal to the converted offset, compute the prefix length as follows.

```rust
let k = n.min(Regs::SIZE.saturating_sub(base));
```

For `k < n`, the suffix begins at `offset.checked_add_bytes(k)` with
length `n - k`. Its first address was validated as part of the original
request. Partition the buffer view and any coverage at index `k`. For `k == n`,
there is no suffix and no need to compute its address. For `k == 0`
yield no steps. This calculation avoids overflow even at `usize::MAX`.

For a nonempty prefix, `end = base + k` fits in `usize` and is at most
`Regs::SIZE`. Start at `pos = base`. For a hit, take `s` and `w` from the
field, or from the current element for an indexed array. Compute

```text
next   = min(end, s + w)
within = (pos - s)..(next - s)
buffer = (pos - base)..(next - base)
```

The two ranges have the same positive length. A region receives
`within.start` and the view of request range `buffer`. A whole field uses `within` to select
which bytes to return or overlay. Advance to `next` after the part's steps
are settled. Stop at `end`. No list of parts needs to be allocated.

An in-bounds miss is padding. Because the macro does not know at expansion
time whether alignment padding between two adjacent fields is zero bytes,
it must not emit match arms for gaps (empty range patterns fail to compile).
Instead, when `pos` misses all non-padding field arms in `part(pos, remaining)`,
find the first non-padding field start strictly greater than `pos` (using
the monotonically increasing declaration-order offsets, or `SIZE` for
trailing padding). This automatically coalesces adjacent explicit and
implicit padding and handles zero-byte gaps cleanly. End the span at the
smaller of that boundary and `end`. Apply the cursor's padding mode once
to this span and continue at its end. An out-of-bounds byte is never
padding.

### Direction and whole-field state transitions

For each non-padding part, check the field's effective direction against
the original guest operation before selecting any steps.

1. On a write to a read-only field, ignore the intersecting bytes. On a
   read of a write-only field, fill just those bytes with its read fill
   byte. Mark that span handled and advance without yielding a step,
   delegating, or touching field scratch.
2. For an allowed region access, yield the exact intersection once.
3. For an allowed whole-field access, treat each indexed element
   independently. A write-only field uses zero extension for partial
   writes, even when its read fill byte is nonzero. Use the table below
   for manual fields.

| Request | Step yielded | Action |
| --- | --- | --- |
| Full read | Read with the caller destination | The read target writes directly to the destination. |
| Partial read | Read into full-width scratch | If supplied, copy `scratch[within]` into `dst[buffer]`. |
| Full write | Write from the caller source | The write source reads directly from the input. |
| Zero-extended partial write | Write from scratch | Clear the active field width and copy the input to `scratch[within]` before yielding the write. |
| Partial write, RMW first phase | Read into full-width scratch | If supplied, overlay `src[buffer]` onto `scratch[within]` and yield the write phase. |
| Partial write, RMW second phase | Write from merged scratch | The write source exposes the entire merged value. |

RMW uses the same read variant as an ordinary read. Keep the phase
internal. No `is_rmw()` method or extra variant is needed for now.
No recursive lookup is needed. A full field in the middle of a larger
write has no read phase. The byte ranges in the table denote logical
views, implemented with checked copies for custom storage.
Keep the phase decision separate from splitting so future partial-write
policies can change it without affecting region handling.

### Automatic loads and stores

Reuse the decoder, `within` and `buffer` ranges and `RegisterValue`
conversions. Each automatic part finishes within one `next_with` call.
Use a local `T::Bytes` array directly for the transfer and any overlay.
No bytes need to survive a yield, so automatic operations neither reserve
nor use cursor scratch. The same rule applies inside `apply`.

| Guest operation | Effect on the instance and request |
| --- | --- |
| Read | Copy the member by value, encode it and deliver only the requested bytes to the destination. |
| Full write | Read the input directly into the local byte array, decode and assign the member once. |
| Partial RMW write | Encode the stored value, overlay the source at `within`, decode and assign once. |
| Partial zero-extended write | Start with a zeroed field, overlay the source at `within`, decode and assign once. |

Use by-value loads and direct assignments, including for indexed elements
of packed blocks. Never borrow a potentially unaligned member, copy the
whole array to update an element, or interpret layout padding as data.
Only the guest direction can trigger a notification. The internal load
for a partial write neither yields a step nor updates coverage.

## Optional byte coverage

The caller supplies storage for one boolean per **request byte**. For a
two-byte request on a four-byte field, coverage has two entries. Untracked
requests need no flag storage. The cursor and handles can carry an optional
borrow of the appropriate flag slice. This keeps tracking choices out of
the generated enum types. The untracked path may still check whether the
borrow is present.

`Request::track(&mut coverage)` first rejects an already tracked request
with `RequestError::AlreadyTracked`. This includes a child or remainder
that inherited coverage. Otherwise, reject a length mismatch with
`RequestError::CoverageLengthMismatch`. Neither error changes any flags.
Only a successful attachment clears the supplied flags. Taking a subrange,
rebasing or delegating preserves the existing flags. Marking a byte twice
has the same effect as marking it once.

### When a byte counts as handled

| Operation | Coverage update |
| --- | --- |
| Manual whole-field read | Mark the requested bytes once the emulator supplies the value and those bytes reach the destination. |
| Manual whole-field write | Mark the requested bytes on consumption or explicit `ignore()`. |
| Backed load or store | Mark only the intersection after delivering the bytes or storing the value, before any notification. A notification changes no flags. |
| RMW read, zero extension or overlay | None. Only the final write or explicit acknowledgment handles the guest bytes. |
| Region copy or ignored write | Mark the copied bytes. An explicit `ignore()` covers the write region. |
| Child request | Borrow the corresponding coverage subslice. Child updates appear directly in the parent. |
| Automatic `read_only` write or `write_only` read | Mark the requested span after ignoring the write or filling the read. |
| Automatic padding | Mark the span after filling a read or intentionally ignoring a write. |
| Exposed padding | Mark bytes filled, copied or explicitly acknowledged, including an intentional `ignore()`. |
| Remainder | This block marks no bytes in the suffix. Forwarding preserves their coverage for the next handler. |
| Skipped handle or unvisited in-block bytes | Leave the corresponding bytes unmarked. |

For a child at parent buffer range `2..6`, child byte 0 refers to parent
buffer byte 2, even when the child block offset is nonzero. In the eight-byte
example, if the child handles Status but skips Count, a caller that handles
Control and Window sees only request bytes `4..6` unhandled.

Borrowing a raw slice cannot tell Boreah which bytes were accessed.
`bytes()` and `bytes_mut()` therefore leave coverage unchanged. After
manual processing, the caller can explicitly acknowledge a range with
`mark_handled(range)` relative to the region's borrowed slice (panicking
on an out-of-bounds or inverted range, matching slice indexing and
`put_bytes`/`copy_to`). Prefer tracked copies or child requests when
automatic checks are wanted.

### Querying coverage

- `cursor.all_handled()` tests only the cursor's in-block prefix (matching
  `part.all_handled()` on a region, which tests only its intersection).
  This allows `debug_assert!(cursor.all_handled())` right after the step
  loop even when `cursor.into_remainder()` is about to be forwarded. Both
  return `true` unconditionally when tracking is disabled, so the caller
  can use the same assertion in either mode.
- After the cursor and any forwarded remainder release their borrows,
  `coverage.all_handled()` and
  `coverage.first_unhandled()` let the owner inspect the entire original
  request (including any forwarded remainder). The latter returns an
  optional request-buffer index. Use `offset.checked_add_bytes(index)`
  to locate that byte in the original address space.
- Coverage measures byte handling. It cannot attest that the device
  accepted a value or that a side effect succeeded. Boreah never raises
  a device error or stops iteration on the basis of coverage.

### Reusing scratch without coverage

The emulator supplies the current field value on each manual RMW read.
`set`, `fill` or an exact-width `put_bytes` makes the corresponding write
ready. Skipping the read leaves no write ready, so the cursor advances to
the next part. This transition is independent of coverage and requires
no clearing or inspection of scratch. Zero extension explicitly clears
the active field on each partial write as part of its value semantics.

For example, a write spanning the last byte of one `u32` and the first
byte of another uses the same four scratch bytes twice. After the first
write they may still contain that field's merged value. The second read
must supply the second field's current value before the cursor can merge
the next byte. Initializing the array once cannot supply either field's
current value.

For a partial guest read, `set`, `fill` and `put_bytes`
commit the requested bytes before returning. A skipped read leaves its
destination untouched. This makes coverage immediately observable after
releasing the handle. Stopping iteration requires no finalization call.
Dropping the cursor abandons outstanding work and never rolls back earlier
device effects. The caller owns synchronization across steps.

## Workspace and implementation constraints

Use a Cargo workspace with a virtual root manifest. The planned layout is

```text
Cargo.toml
doc/
    DESIGN.md
boreah/
    Cargo.toml
    src/lib.rs
    tests/
boreah-macros/
    Cargo.toml
    src/lib.rs
```

Consumers depend on `boreah` alone. The library depends on the proc-macro
crate and re-exports `reg_block`. Keep end-to-end expansion tests
in the library's integration tests so the dependency stays one-way.

- Share splitting, cursor state, buffers and byte coverage in the library.
  Generate constants, lookup, enums and typed handles for each layout.
- Forbid unsafe code in both crates and in generated code. Compile an
  expansion under `#![forbid(unsafe_code)]`. Use static dispatch. No
  runtime construction of layout tables, heap allocation in the access
  path or allocation proportional to a field count.
- Use checked arithmetic and slicing for request inputs. Guest-provided
  offsets, lengths and buffer contents must never provoke a panic when
  backing and conversion implementations uphold their contracts.
  Keep scratch bounded at compile time.
- Prefer `core` in the runtime and generated code. Support for `no_std` is
  desirable but optional. The host proc macro may use `std`. Target stable
  Rust. No minimum supported Rust version has been selected.

### Implementation order

1. Derive layout constants and test decoding, padding and indexed arrays.
2. Implement the slice-backed cursor, whole-field operations, both partial
   write policies, read-only fields and remainder handling. Run the
   two-register example.
3. Exercise delegation, custom storage, borrowed scratch and coverage
   through the same cursor logic.
4. Add backed mode using the existing decoder and conversions. Run the
   two-register example in both modes and compare the resulting bytes.
5. Complete the direction attributes, generated name overrides and private
   layouts. Keep the manual two-register example unchanged throughout.

## Acceptance tests

1. Compare every subrange of small padded and contiguous layouts against
   a byte-by-byte reference. Check bounds, overflow, metadata, `HAS_PADDING`
   and padding. Verify both automatic-fill (`Step`) and exposed-padding
   (`ExposedStep`) modes, clipped and trailing spans, child block offsets,
   `range()`/`block_range()` helpers, and the coverage difference between
   ignoring and skipping a write.
2. Verify the [worked examples](#worked-examples), nonzero child offsets
   and nested reads and writes.
   Check pointer identity for region subslices. Verify zero scratch for an
   all-region block and unchanged parent scratch as a window grows.
3. Compare whole-field accesses to a native-order byte model, including
   partial/full/partial requests. Confirm typed operations work on unaligned
   caller slices, for `[u8; N]` whole fields and for consumer-defined
   `RegisterValue` newtypes (including a `#[repr(transparent)]` big-endian
   wrapper inside a `#[repr(C, packed)]` block). Round-trip every byte
   pattern for a small newtype and reject a mismatched `Bytes` width at
   typed method instantiation. Compile a custom field using only byte
   operations and verify caller length mismatches
   panic on `put_bytes`/`copy_to`.
4. Run identical requests with and without tracking. Compare data and
   step order. Check skipped operations, both RMW phases, early exit,
   nested coverage, repeated and overlapping marks, raw slice
   acknowledgments and reuse of the flag array. Repeat with caller-owned
   scratch containing nonzero bytes (and verify the borrowed-scratch cursor
   type does not include `[u8; SCRATCH_SIZE]` in its own size). Skip the
   second RMW read across two fields and check that no second write appears.
   Verify that skipped reads preserve the caller's destination bytes.
   Reject repeated tracking on top-level requests, children and remainders
   without clearing either flag array. Check that an empty match arm can
   skip a handle and that tracking reports the omitted bytes.
5. Test each access index type at its highest address, around its maximum
   length and with an explicit count exceeding the supplied slice or custom
   backing (`read_len`, `write_len`, `from_sink_len`, `from_source_len`,
   `new_len`). Check exact-end, straddling and wholly outside requests,
   early exit, suffix rebasing and preservation of direction, bytes and
   coverage. Include a wider-than-host offset and the no-remainder invariant
   for child blocks. For a straddling transfer, check that a completed
   prefix passes `cursor.all_handled()` while the original coverage still
   identifies an unhandled suffix if it is discarded. Run the
   [two-page read](#retrieving-the-remainder) and check that filling the
   forwarded suffix preserves the prefix and completes coverage.
6. Compile and run the [two-register example](#one-write-across-two-registers)
   as written. Verify the write at offset 1 yields only a Control read and
   a Control write. Check that the full read returns the updated Control
   byte and unchanged Status bytes. Separately, pass a two-byte write at
   offset 3 directly to the handler and verify the assertion fires before
   either register changes. Test a bus that rejects the same out-of-block
   write with an error before dispatch.
   Compile a consumer using `while let` and reject one that uses
   an earlier step after borrowing the cursor again. Check invalid declarations.
   Try a `no_std` consumer to assess portability.
7. Test literal and aliased indexed arrays, constant expressions, indexed
   delegation, partial edge elements, and a request crossing multiple
   array elements into a different field. Check element indices, child
   offsets, scratch bounds and the count of emitted lookup arms.
8. Verify that adjacent explicit and implicit padding coalesces, with
   correct offsets for clipped spans and zero-byte gaps between adjacent
   fields. Test metadata round trips, namespace overrides, relative type
   paths in `keep`/`private` modes, restricted visibility and collisions.
   With name overrides, compile `.expose_padding()` on both owned and
   borrowed cursors using inferred cursor types and the renamed step alias.
9. Compile `keep` with and without a module and `private` with explicit
   and derived module names. Reject `move`. In private mode check that
   the original path disappears and that relative field types and array
   length constants resolve in the declaration scope. Inspect the public
   API for leaks of the hidden layout type and reject access to `Block.inner`
   from an external crate. Check `private_interfaces` with a private value
   type exposed by a public enum. Verify an array of opaque blocks preserves
   size, alignment and subsequent field offsets in a parent.
10. Compile ordinary, `packed`, `packed(2)` and `align(N)` examples with
    warnings denied. Exercise lookup, metadata and splitting in const
    contexts and compare runtime decoding with a byte map. Test an
    unaligned field, an indexed array, a nested block and a single padding
    byte. Verify custom names across all three enums and diagnostics for
    duplicate names. Include a gap made solely of explicit padding in a packed
    layout and assert `HAS_PADDING`. Check that Rust rejects an explicitly
    aligned child in a packed parent, including through a transparent wrapper.
11. Inspect optimized code for a known lookup, a dynamic lookup and
    a crossing request. Check for runtime layout construction and repeated
    decoding of the same RMW part. Benchmark a small block, a sparse block
    and a large indexed array before setting performance targets.
12. Repeat partial writes to differently sized fields using nonzero
    scratch. Check zero extension and RMW for ordinary and indexed fields.
    Verify `read_only` and `write_only` (default and custom fill byte,
    whole, indexed, region and block-level) omit opposite enum variants,
    skip RMW reads, update coverage automatically and reject conflicting
    attributes. Exercise opposite field overrides, `read_write`, inherited
    and overridden fill bytes and a partial write to a write-only region.
    For automatic padding, read-only writes and write-only reads, verify
    that cursor construction and queries leave data and coverage unchanged.
    For a wholly automatic prefix, the first cursor call must return `None` with
    all expected fills and coverage updates complete. Repeat with an
    automatic tail after a yielded step. Check that stopping after the
    step leaves the tail untouched and driving to `None` handles it.
    Verify read-only, write-only and paired name overrides
    resolve to the same field identity. Check collisions in each enum
    independently.
13. Compare slices, arrays and non-contiguous storage on the same byte
    ranges, including `Io::Read`/`Io::Write` requests with custom `D`/`S`
    types across RMW reads and child delegation. Include nested views,
    rebased remainders and automatic padding. Instrument backing calls to
    verify exact, in-bounds transfers and that invalid requests cause no
    transfer. Compile standalone calls to all slice and single-backing
    constructors (including `_len`) without expected result types.
14. Compile a generic adapter using `ByteSource + ByteSink` and a single
    `len()` call. Exercise both directions on one array and one slice.
    Run a partial RMW write from a source-only type and verify that the
    caller's input stays unchanged.
15. Contrast explicit `ignore()`, read `fill()` (both on individual handles
    and via enum-level `RegsRead::fill` / `RegsWrite::ignore` across mixed
    field widths and regions) and skipped handles with coverage enabled and
    disabled. Include the final write of an RMW pair and verify that a
    skipped read never produces a write.
16. Reject empty blocks, zero-sized members, zero-length arrays and
    arrays of zero-sized elements, including aliases. Compile padding-only
    and region-only blocks and blocks with one empty access enum. Exercise
    both step aliases and cursor modes for each. Test whole-block gating
    in both configurations and verify the diagnostic for conditional members.
17. Format steps with backing and field types that do not implement
    `Debug`. Check the reported coordinates and verify no buffer access,
    cursor advancement or coverage change.
18. Compare backed and manual execution over every subrange of a small
    block, including partial reads, RMW, zero extension, restricted
    directions, packed indexed fields and a custom byte-order wrapper.
    Repeat with both scratch forms, custom request buffers and tracking.
    Verify `apply` agrees with driving `next_with` to `None`, preserves
    the remainder and works on a caller's copy without changing the original.
    Assert zero cursor scratch for fully automatic and notification-only
    blocks, including large backed fields. Check that the mixed queue
    needs two bytes and that automatic accesses leave caller-supplied
    scratch untouched.
19. Run the mixed queue example. Check that only manual fields and regions
    yield access handles. Verify notifications follow completed transfers
    in address order, including same-value stores and indexed operations.
    Exercise `notify(read, write)` on a partial RMW write and expect only
    the write notification. Confirm ignored writes and fixed-fill reads
    generate none. Stop at a notification and verify the data and coverage
    are committed only through that part. Mutate a later field in the
    handler and check that the next access observes it.
    Exercise `field()` and `index()` in const contexts on scalar and
    indexed notifications in both directions, including a name override.
20. Compile handlers that reborrow the entire device while holding a step.
    Test notification-only blocks, empty enums, name overrides and exposed
    padding. Reject `apply` with manual steps, notifications or exposed
    padding. Reject invalid attribute combinations and missing storage
    trait bounds. Confirm manual fields still allow byte-only access.
    Compile `#[reg(indexed, manual)]` and check element indices, partial
    writes and a one-element scratch contribution. Reject `manual(read)`
    and `manual(write)`.
