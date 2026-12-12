# Boreah — Byte-Oriented Register Emulation Access Helper

**Status** — Implemented V1. Integer values use native byte order. Partial
writes support read-modify-write (RMW) and zero extension. Deferred:
attributes asserting expected offsets or sizes, runtime-sized banks,
variable element spacing, conditional members, per-direction `manual`,
and `layout = "move"`.

`#[reg_block]` turns a C-layout struct into a byte-addressed parser. Rust
computes the layout and scratch bound at compile time. At runtime the
caller drives a cursor over one bus request and matches on the resulting
field and padding operations. Device state, side effects, errors and
synchronization stay with the caller. Boreah replaces propolis' `RegMap`,
whose callers motivate the feature set.

## Example: one write across two registers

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

The write yields a Control read (the RMW merge), then a Control write of
the merged value. The byte landing in `status` is ignored automatically;
there is no `DeviceWrite::Status` variant. The read visits both read arms
in address order. The assertion checks the bus's containment guarantee
before any effects. With `#[reg_block(backed)]` the whole handler
reduces to `cursor.apply(self)` (see [backed mode](#backed-mode)).

## Scope and terms

A **byte** is the smallest unit. Every offset, length, width and range
counts whole bytes, and ranges are half-open. A request may start at any
byte, including mid-field. Bit fields and sub-byte accesses are out of
scope; device code interprets the values it receives.

**Read** and **write** always name the operation requested of the device.
One guest request can yield several steps; a guest write can yield a
device read followed by a device write.

| Term | Meaning |
| --- | --- |
| Block | The consumer's `#[repr(C)]` struct describing an address map. |
| Field | A non-padding member. Identified by the generated `Field` enum, independent of any request. |
| Part | The intersection of a request with one field, indexed element or padding span. A part can need several steps. |
| Request | Direction, block offset, borrowed buffer and optional coverage for one transfer. |
| Cursor | Decomposes one request and lends one step at a time. |
| Handle | Object through which a handler accesses request bytes or scratch: `ReadTarget`, `WriteSource`, `ReadRegion`, `WriteRegion`, `ReadPadding`, `WritePadding`. |
| Scratch | Fixed-size cursor storage for manual whole-field operations that are not a direct view of the request buffer. |
| Remainder | The suffix of a request beyond the end of the block. |
| Coverage | Optional per-request-byte record of which bytes were handled. |

## Declaring a block

### Field handling

| Mode | Selected by | Handler sees | Partial write | Scratch contribution |
| --- | --- | --- | --- | --- |
| Manual whole field | Default on manual blocks; `manual` on backed blocks | Whole-value `ReadTarget` / `WriteSource` | RMW or zero extension | Field width (one element if indexed) |
| Backed whole field | Default on `#[reg_block(backed)]` | Nothing, or a notification | Merge with or zero-extend the stored value, store once | Zero |
| Region | `region` | Exact intersection as `ReadRegion` / `WriteRegion` | Forwarded once, exactly | Zero |
| Padding | `padding`, or implicit alignment gaps | Nothing, or exposed padding steps | Ignored | Zero |

A child block and an opaque byte window both use `region`. The handler can
open another cursor on the lent bytes or process them directly. Only the
child knows which of its own fields need whole-value handling. Selection is
explicit and independent of field size; an unmarked `[u8; 4096]` is one
4 KiB whole field.

### Attribute reference

Apply `#[reg_block(...)]` to the struct. It recognizes `#[reg(...)]` on
fields without an import. Options combine within one attribute.

| Block option | Effect |
| --- | --- |
| `backed` | Load and store ordinary fields on a caller-supplied instance. Requires `layout = "keep"`. |
| `read_only`, `write_only`, `write_only(fill = byte)` | Default direction of non-padding fields. Default is read-write. |
| `module = name` | Place generated items in `name`. |
| `layout = "keep"` (default) / `"private"` | Keep the struct, or replace its public path with an opaque `module::Block`. |
| `read`, `write`, `field`, `step`, `exposed_step`, `notify` | Override generated type names. `notify` only on backed blocks. |

| Field option | Effect |
| --- | --- |
| `indexed` | Split the outer array dimension into elements. |
| `region` | Delegate the exact intersection. |
| `padding` | Reserved space. Must appear alone. |
| `manual` | Backed blocks only: handle a whole field manually in both directions. |
| `read_only`, `write_only`, `write_only(fill = byte)`, `read_write` | Field direction, replacing the block default. |
| `partial_write = "rmw"` (default) / `"zero"` | Partial-write policy for whole fields and elements. |
| `notify(read)`, `notify(write)`, `notify(read, write)` | Backed whole fields only: notify after a completed guest access. |
| `name = Ident` | Field identity and default variant name. |
| `read_name = Ident`, `write_name = Ident` | Manual access variant names per direction. |

Rejected combinations (each diagnosed at the field):

- `padding` with any other option.
- `manual` on manual blocks or regions; `manual(read)` / `manual(write)`.
- `notify` on manual fields, regions, padding or non-backed blocks;
  duplicate notify directions; a notify direction the field disallows.
- `read_name` / `write_name` on automatically stored fields or on a
  disabled direction.
- `partial_write` on regions and read-only fields; `"rmw"` on write-only
  fields.
- Duplicate options, conflicting directions at one level, and
  `cfg` / `cfg_attr` on members (gate the whole block with `#[cfg]` above
  `#[reg_block]` instead).

### Directions

1. Start from the block direction (read-write unless set).
2. An explicit field direction replaces it. `read_write` is valid anywhere.
3. A write-only field's fill byte is its own, else the block's write-only
   fill, else `0`.

| Direction | Manual access variants | Disallowed access |
| --- | --- | --- |
| `read_only` | `Read` only | Full and partial writes are ignored and marked handled, with no RMW read. |
| `write_only` | `Write` only | Reads are filled with the fill byte and marked handled. Partial whole-field writes zero-extend. |

Every non-padding field has a `Field` variant. Automatically stored fields
can generate notifications but never appear in `Read` or `Write`.

Both compose with `indexed` and `region`. A disallowed region access is
filled or ignored without delegating. An allowed partial write to a
write-only region still delegates exactly the intersecting bytes. Manual
fields still need scratch for partial reads of read-only fields and
zero-extended writes of write-only fields.

To log invalid writes to a read-only register, declare it read-write with
`partial_write = "zero"` and call `ignore()` in the write handler.

### Partial writes

| `partial_write` | Steps for a partial write | Bytes outside the request |
| --- | --- | --- |
| `"rmw"` | Read the whole value, overlay the incoming bytes, write the whole value | Keep the supplied old value |
| `"zero"` | Write once | Zero |

A full write is passed through once under either policy; reads are
unaffected. The policy applies per element on indexed fields. RMW uses the
ordinary read variant; `ReadTarget::is_rmw()` distinguishes a merge read
from a guest read so read side effects (clear-on-read) can be skipped.
`"zero"` suits write-one-to-clear masks. A one-byte write of `0xaa` at
offset 1 of a `u32` yields one write of `[00, aa, 00, 00]`.

### Indexed arrays

`indexed` applies to the outer dimension of an array, literal or aliased.
The library's sealed `RegisterArray` (implemented for `[T; N]`) supplies
`Element` and `COUNT`, so aliases resolve through the compiler. A
non-array fails the trait bound. Count and element size must be positive.
Without `indexed`, an array is one whole field; with only `region`, one span.

For a hit at block position `pos` in an array at `start` with element
size `stride`:

```text
index         = (pos - start) / stride
element_start = start + index * stride
end           = min(request_end, element_start + stride)
```

Each element is an independent part: whole fields run the whole-field
algorithm (and partial-write policy) on that element; regions lend the
intersection at element-relative offset `pos - element_start`. Variants
carry the `usize` element index before the handle. One array yields one
lookup arm and at most one access or notification variant per direction,
regardless of length.

Example: a two-byte write three bytes into `channels: [Channel; N]`
(4-byte `Channel`) yields `Channels(0, part)` at offset 3 length 1, then
`Channels(1, part)` at offset 0 length 1. The same write across
`counters: [u32; N]` yields two read/write pairs.

### Layout rules

- Named-field, non-generic structs without `where` clauses, with at least
  one member and `#[repr(C)]`. `packed`, `packed(N)` and `align(N)`
  modifiers are allowed; Rust enforces their constraints (no `packed` with
  `align`; no aligned type inside a packed block, even through a nested
  block or transparent wrapper). `repr(C)` is required because the decoder
  relies on declaration-order offsets.
- Every member must be positive-sized, including arrays, elements, regions
  and padding. Checks are unconditional const evaluations, so aliases and
  length expressions are covered even if no cursor is built.
- Offsets come from `offset_of!` and sizes from `size_of`, so alignment and
  trailing padding are exact for the target. Packing an outer block
  preserves the internal layout of its children.
- Generated code never references a potentially unaligned member: manual
  fields work on byte slices and backed fields are loaded and stored by
  value, including indexed elements.
- Region-only and padding-only blocks are valid. Directions with no manual
  operations produce empty enums.

### Names and placement

Variant identity is `name`, else the member name in UpperCamelCase
(diagnosing names that do not form an identifier). Each access enum
inherits the identity unless `read_name` / `write_name` override it; both
variants report the same identity through `field()`. Notification variants
append `Read` or `Written` to the identity. Collisions are diagnosed
separately for `Field`, `Read` and `Write`. `field.name()` always returns
the original member name.

| Arguments | Layout available | Generated names |
| --- | --- | --- |
| None | `Bank` | `BankRead`, `BankWrite`, `BankField`, `BankStep`, `BankExposedStep`, `BankNotify` (backed) |
| `module = bank` | `Bank`, re-exported as `bank::Block` | `bank::Read`, `bank::Write`, … |
| `layout = "private"` | Only opaque `bank::Block` | Module defaults to snake_case of the struct |

Generated siblings and the module take the struct's visibility. In
private mode, the original struct becomes a hidden, private layout
in the declaration scope, and `Block` is a `#[repr(transparent)]` wrapper
with a private field; it preserves size and alignment, so a parent can
declare `#[reg(indexed, region)] banks: [bank::Block; 4]`. Derives on the
struct do not carry over to `Block`. `backed` requires `keep` because the
wrapper exposes no instance. Module placement requires a module-level
declaration. Field types and array lengths resolve in the declaration
scope (including `Self`) in every placement.

Manual whole-field value types appear in public `Read` / `Write` payloads
and must be as visible as those enums; `private_interfaces` is reported at
the field type. Stored values, regions and padding expose no types.

The macro finds the runtime through `Cargo.toml`, so a renamed `boreah`
dependency works. In a macro that produces a manual field type, use the
block's name instead of `Self`.

## Generated API

For a manual block `Regs` with `control: u32`, `#[reg(region)] channel:
Channel` and `#[reg(region)] window: [u8; 4096]`:

```rust
#[must_use]
pub enum RegsRead<'a, I: AccessIndex = usize, D: ByteSink + ?Sized = [u8], S: ByteSource + ?Sized = [u8]> {
    Control(ReadTarget<'a, u32, I, D, S>),
    Channel(ReadRegion<'a, I, D, S>),
    Window(ReadRegion<'a, I, D, S>),
}
// RegsWrite: same shape with WriteSource / WriteRegion.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RegsField { Control, Channel, Window }
```

Non-empty access enums always take `<'a, I, D, S>`; handles carry unused
parameters as `PhantomData`, so adding or removing `region` never changes
the enum's arity. Empty enums take no parameters. Field `///` docs are
forwarded to every variant.

Access enums provide `field()`, `index()` (element index or `None`), and
`RegsRead::fill(byte)` / `RegsWrite::ignore()` forwarding to whichever
handle is active.

Backed blocks also generate a `Copy` `RegsNotify` enum (possibly empty),
e.g. `ControlWritten`, `EventsRead`, or `SizesWritten(usize)` for an
indexed field. It provides `const fn field()` and `const fn index()`.

| Item | Meaning |
| --- | --- |
| `Regs::SIZE` | `size_of::<Regs>()` including padding |
| `Regs::MAX_FIELD_SIZE` | Largest non-padding field, arrays counted in full, or `0` |
| `Regs::SCRATCH_SIZE` | Largest manual whole value (one element if indexed), or `0` |
| `Regs::HAS_PADDING` | Sum of non-padding field sizes is less than `SIZE` |
| `Regs::FIELDS` | Non-padding fields in declaration order, one entry per array |
| `Regs::locate(pos)` | `Some(field)` for any byte of a field; `None` for padding or out of range |
| `field.name()`, `offset()`, `size()`, `range()` | Member name and full declared extent |

All of these are `const`. Padding has no identity and is omitted from
`FIELDS`, the enums and both maxima.

`Debug` is implemented for field identities, access enums, steps and
handles. It reports metadata only, never touches buffers, scratch,
cursor state or coverage, and requires `Debug` on neither value nor
backing types:

```text
Read(Control { handle: ReadTarget { width: 4 } })
Read(Channels { index: 0, handle: ReadRegion { offset: 0, length: 4 } })
Padding(ReadPadding { block_offset: 1, length: 3 })
```

## Requests and buffers

### Access index

Request offsets and lengths use one sealed unsigned type
`I: AccessIndex` (`u8`, `u16`, `u32`, `u64`, `usize`; default `usize`),
normally inferred from the offset argument. The type belongs to the
request, not the block. Child requests inherit it. Layout constants,
metadata, `locate`, coverage and slice indices use `usize`, with checked
conversion between the domains and no truncation. A register's value type
is independent of `I`.

### Construction and validation

```rust
pub enum Io<'a, D: ?Sized = [u8], S: ?Sized = [u8]> {
    Read(&'a mut D),
    Write(&'a S),
}
```

| Constructor | Defined on | Buffer |
| --- | --- | --- |
| `read`, `read_len`, `write`, `write_len` | `Request<'a, I, [u8], [u8]>` | Slices |
| `from_sink`, `from_sink_len` | `Request<'a, I, D, [u8]>` | Custom destination |
| `from_source`, `from_source_len` | `Request<'a, I, [u8], S>` | Custom source |
| `new`, `new_len` | `Request<'a, I, D, S>` | Either, via `Io`; the other type comes from context |

Fixing the unused buffer type lets single-backing constructors infer
without annotations. `_len` forms take a checked prefix of larger storage
(e.g. a fixed staging buffer).

Construction rejects an empty request, a length beyond the buffer, a
length not representable in `I`, and a last byte not representable in
`I`. For `n` bytes it checks `offset + (n - 1)`; the exclusive end may be
one past `I::MAX`.

| Offset | Length | `I = u8` |
| --- | --- | --- |
| 255 | 1 | Valid |
| 254 | 2 | Valid |
| 255 | 2 | `AddressOverflow` |
| 0 | 256 | `LengthOverflow` |

Construction, `track` and `rebase` share
`RequestError { Empty, ShortBuffer, LengthOverflow, AddressOverflow,
CoverageLengthMismatch, AlreadyTracked, RebaseUnderflow }`, which
implements `Display` and `Error`. A rejected request produces no steps
and no backing transfer. Crossing the block end is valid and produces a
remainder.

### Backing traits

```rust
pub trait ByteBuffer { fn len(&self) -> usize; fn is_empty(&self) -> bool { … } }
pub trait ByteSource: ByteBuffer { fn read_at(&self, offset: usize, dst: &mut [u8]); }
pub trait ByteSink: ByteBuffer { fn write_at(&mut self, offset: usize, src: &[u8]); }
```

Implemented for `[u8]` and `[u8; N]`. Operations are infallible and
transfer the whole slice; `len()` is stable for the borrow. Boreah calls
them only with in-range offsets; a safe implementation must stay memory
safe anyway. External resources that can fail must be staged outside
this interface. No contiguous mapping is required. Long fills use bounded
chunks. A type implementing both traits serves both directions; a request
borrows only what its direction needs. A partial RMW write never touches
`D`, so a source-only backing supports it.

A view is a borrow, a start index into the backing and a length.
Subviews (parts, regions, child requests, remainders) are validated
against their parent and offset with checked arithmetic; coverage is
narrowed alongside. Nothing is copied or allocated.

The caller initializes every buffer. Boreah never prefills a read
destination; skipped bytes keep their contents.

## Driving a cursor

The macro implements `RegBlock` and exposes both trait constructors
directly on the block. For a slice request with a `usize` offset,
`Regs::access(request)` returns a `Cursor<'a, Regs>` with inline scratch.
`Regs::access_with_scratch(request, &mut scratch)` returns a
`BorrowedCursor<'a, 's, Regs>`. The separate scratch lifetime `'s` lets a
caller reuse the array when forwarding the remainder of request `'a`.

Both constructors use the block's exact `Scratch` type,
`[u8; Regs::SCRATCH_SIZE]`. Borrowed scratch contents may be arbitrary on
entry and are unspecified afterward. Zero extension clears only the active
width. Construction and queries never transfer bytes.

### Steps

```rust
#[must_use]
pub enum Step<R, W, N = Infallible, P = Infallible> {
    Read(R), Write(W), Notify(N), Padding(P),
}

#[must_use]
pub enum Padding<'a, I = usize, D: ?Sized = [u8], S: ?Sized = [u8]> {
    Read(ReadPadding<'a, I, D>),
    Write(WritePadding<'a, I, S>),
}

pub type RegsStep<'a, I = usize, D = [u8], S = [u8]> =
    Step<RegsRead<'a, I, D, S>, RegsWrite<'a, I, D, S>>;
pub type RegsExposedStep<'a, I = usize, D = [u8], S = [u8]> =
    Step<RegsRead<'a, I, D, S>, RegsWrite<'a, I, D, S>, Infallible, Padding<'a, I, D, S>>;
```

Manual blocks use `Infallible` for `N`; backed blocks use their notify
enum. A by-value `match` (Rust 1.82+) omits arms whose payload is
uninhabited, so handlers match only what the block can produce. Matching
through a reference, or code generic over `N` / `P`, needs explicit
`Notify(n) => match n {}` arms. When both access enums are empty the
default alias takes no parameters; the exposed alias always does.

`next(&mut self)` (manual, `RegBlock<Instance = ()>`) or
`next_with(&mut self, regs: &mut Regs)` (backed, `Instance = Regs`)
returns `Option<CursorStep<'_, Regs, I, D, S, M>>`, which normalizes to
the block's step alias. The step borrows the cursor, so this is a
lending loop (`while let`), not an `Iterator`. Each call processes
automatic spans in address order (padding, disallowed directions, stored
fields) until it reaches a step or the end of the in-block prefix. Drive
to `None`; if nothing needs a step, the first call completes the prefix.
Stopping early leaves later spans untouched and never rolls back earlier
effects.

### Padding

Explicit `padding` members and alignment gaps are the same thing.
Adjacent spans coalesce. A span reports the first requested byte as its
block-relative offset, even mid-span (also inside a delegated child).

| Mode | Padding read | Padding write |
| --- | --- | --- |
| Default / `.with_padding_fill(byte)` | Fill with `byte` (default `0`) | Ignore |
| `.expose_padding()` | `Step::Padding(Padding::Read(_))` | `Step::Padding(Padding::Write(_))` |

Both builders consume the cursor and affect only padding not yet
processed, so calling them mid-iteration is well defined.
`expose_padding` changes the step type.

### Backed mode

`next_with` borrows the instance only for the call, so the handler can
use the instance and the rest of the device while holding a step. Supply
the same logical instance every call; the cursor keeps no reference or
snapshot, and handler changes are visible to later parts. Instances are
updated in place, never copied wholesale. Stored value types must be
`Copy + RegisterValue`; the block itself need not be.

Notifications follow a completed guest access in the requested direction,
once per access (including partial accesses and same-value stores), and
once per intersected element of indexed fields. They carry only identity
and index. The cursor stops at each one after committing the transfer and
marking coverage. A synthetic RMW load, ignored write, fixed-fill read or
padding never notifies; a partial RMW write with `notify(read, write)`
notifies only the write.

```rust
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

while let Some(step) = cursor.next_with(&mut self.regs) {
    match step {
        Step::Read(QueueRegsRead::Status(out)) => out.set(self.regs.status),
        Step::Write(QueueRegsWrite::Status(input)) => self.regs.status &= !input.get(),
        Step::Notify(QueueRegsNotify::ControlWritten) => self.enabled = self.regs.control & 1 != 0,
        Step::Notify(QueueRegsNotify::EventsRead) => self.regs.events = 0,
    }
}
```

`address` and `length` need no arms. Only `status` needs scratch
(`SCRATCH_SIZE == 2`); `address` still counts toward `MAX_FIELD_SIZE`.

`apply(&mut self, regs)` exists only on cursors with automatic padding
over blocks implementing `Automatic`, which the macro emits for backed
blocks with empty `Read`, `Write` and `Notify` enums. It drives the prefix
to completion and leaves the cursor available for coverage and remainder
queries, so it can never discard a step.

### Remainder

The cursor yields steps only for the prefix inside `0..SIZE`. The rest is
the remainder, fixed at construction and independent of handling or
padding mode.

| Block size | Offset | Length | In-block | Remainder |
| --- | --- | --- | --- | --- |
| 8 | 6 | 2 | `6..8` | None |
| 8 | 6 | 4 | `6..8` | offset 8, length 2 |
| 8 | 8 | 2 | None | offset 8, length 2 |

- `has_remainder()` before iterating: assert containment, or return a bus
  error before side effects.
- `into_remainder()` (`#[must_use]`) consumes the cursor and returns the
  suffix with its direction, index type, buffer view and coverage; its
  bytes are untouched. `rebase(origin)` subtracts the next mapping's base
  with a checked operation. Dropping the cursor discards the suffix.
- Unvisited in-block bytes never become remainder; coverage detects them.
- An offset not representable in `usize` makes the whole request remainder.

A region whose type is a block (including each element of an indexed
region) lends a request clipped to that field, so the child cursor never
has a remainder and can assert so.

## Handles

### Whole fields

`ReadTarget` and `WriteSource` always represent the complete value of
`size_of::<T>()` bytes, whether backed by the request buffer (full
access) or scratch (partial access or merge).

| Method | Notes |
| --- | --- |
| `ReadTarget::set(self, T)`, `WriteSource::get(self) -> T` | Require `T: RegisterValue` |
| `put_bytes(self, &[u8])`, `copy_to(self, &mut [u8])` | Exact width; panic on length mismatch |
| `ReadTarget::fill(self, byte)` | Whole value, also valid during RMW |
| `WriteSource::ignore(self)` | Acknowledge without applying |
| `width()`, `ReadTarget::is_rmw()` | Metadata |

```rust
pub trait RegisterValue: Sized {
    type Bytes: ByteArray; // sealed; [u8; N]
    fn from_bytes(bytes: Self::Bytes) -> Self;
    fn to_bytes(self) -> Self::Bytes;
}
```

Bytes are in address order. `from_bytes` must accept every pattern
(including any partial-write result) and round-trip exactly, and neither
conversion may panic; these are behavioral contracts. A const assertion
checks `size_of::<T>() == size_of::<T::Bytes>()` when a typed method is
instantiated. Built-in: all fixed-width integers (native order) and
`[u8; N]`. Explicit-endian or bitfield newtypes implement it without
`unsafe`. Byte-only access needs no trait. Typed access never casts
caller bytes to a reference or reads a Rust object's padding.

### Regions and padding

Regions report `offset()` (relative to the field or element) and `len()`
as `I`, plus `range()`, `offset_usize()` and `len_usize()` for slicing.
Padding reports `block_offset()`, `len()` and `block_range()`.

| Operation | Read region / padding | Write region / padding |
| --- | --- | --- |
| By value, marks handled | `fill(byte)`, `put_bytes(src)` | `copy_to(dst)`, `ignore()` |
| Raw access, no marking | `bytes_mut()` | `bytes()` |
| Manual acknowledgment | `mark_handled(range)` | `mark_handled(range)` |
| Delegation (regions only) | `request(&mut self)` | `request(&mut self)` |

Raw access is available only on contiguous backings. `mark_handled` is
relative to the handle and panics on inverted or out-of-range input.
`request()` reborrows the view and coverage, preserves direction, `I`,
`D` and `S`, and sets the child offset to `offset()`; afterward
`part.all_handled()` reports the child's handling. Regions are exact
views: no widening, merge or staging.

### Acknowledgment rules

Every consuming method acknowledges its bytes. Dropping a handle
(including via an empty match arm) leaves them unmarked; `#[must_use]`
catches discarded expressions but not explicit drops. Dropping an RMW read
target suppresses the dependent write. Ignoring the final write of an RMW
acknowledges only the guest's bytes; the device read has already happened.
To avoid it, use zero extension or a region.

## Coverage

`Coverage::new(&mut flags)` wraps one `bool` per request byte (not per
field byte). `Request::track(&mut coverage)` checks `AlreadyTracked`
first (including inherited coverage on children and remainders), then
`CoverageLengthMismatch`, and clears the flags only on success.
Subviews, rebasing and delegation share the same flags; marking is
idempotent.

| Operation | Marks |
| --- | --- |
| Manual whole-field read | Requested bytes, once delivered to the destination |
| Manual whole-field write | Requested bytes, on consumption or `ignore()` |
| RMW read, zero extension, overlay | Nothing |
| Backed load or store | The intersection, before any notification |
| Disallowed direction, automatic padding | The span, after fill or ignore |
| Region or exposed padding | Bytes copied, filled, ignored or `mark_handled` |
| Child request | Directly in the parent's flags |
| Remainder | Nothing in this block |

`cursor.all_handled()` covers only the in-block prefix and a region's
`all_handled()` only its intersection, so `debug_assert!` works before
forwarding a remainder; both return `true` when untracked. After borrows
end, `coverage.all_handled()` and `first_unhandled()` cover the whole
original request. Coverage records handling only; it never stops
iteration or attests that the device accepted a value.

## Mechanics

### Dispatch

The runtime checks direction once per cursor call and lends a `Reader`
holding `&mut D` or a `Writer` holding `&S`. Keeping the backing types
separate lets a device accept writes from a read-only source. During
a manual RMW write, the handler supplies the old value through cursor
scratch, so the request still needs only `&S`. Delegation preserves both
types so a child handler can accept the same request type as its parent.

The macro implements a hidden `Dispatch` trait for each block. For each
field, the loop passes the reader or writer by value to `Dispatch::read`
or `Dispatch::write`. A single match on field identity returns one of two
`ControlFlow` variants.

- `Continue(side)` returns the reader or writer to the loop after a fill,
  ignored write, or stored transfer without a notification.
- `Break(step)` yields a notification after a stored transfer or consumes
  the reader or writer to build a manual handle. The handle can borrow
  the cursor for the rest of the call because the loop ends here.

Passing the side by value lets the loop advance only when dispatch
returns it. The same match can therefore build a handle directly,
without a second match on field identity. Moving the side leaves the
buffer and scratch in place. Padding follows the same rules.
`AutoPadding` fills or ignores the span and continues. `ExposedPadding`
yields a padding handle.

Only the writer checks for a pending RMW phase. It does so before testing
whether the prefix is exhausted, since the read phase may already have
reserved the last byte.

Splitting the loop by direction keeps RMW checks off the read path but
gives the compiler two places to inline the decoder. When changing
dispatch, compare the sparse and interleaved layouts in
`benches/access.rs`. Include runtime offsets so constant folding cannot
hide the cost of decoding a guest address.

### Decoding

Generated `const` code computes offsets with `offset_of!` and widths with
`size_of`, then `locate(pos)` matches named inclusive ranges, one arm per
non-padding field (inclusive patterns avoid
`non_contiguous_range_endpoints` warnings; public ranges stay half-open).
A private `const fn part(pos, remaining)` returns the field or padding
span, element index, local offset and clipped length, or `None` for zero
remaining or `pos >= SIZE`. A miss is padding; its end is the first field
start greater than `pos` in declaration order, or `SIZE`, which coalesces
adjacent padding and tolerates zero-byte gaps without emitting empty
range patterns. No layout tables are built at runtime.

### Splitting

With `base = offset as usize` and request length `n`, the in-block prefix
is `k = n.min(SIZE.saturating_sub(base))`, overflow-free at `usize::MAX`.
The suffix starts at `offset + k` (already validated). For each part with
field start `s` and width `w`:

```text
next   = min(end, s + w)
within = (pos - s)..(next - s)     // field-relative
buffer = (pos - base)..(next - base) // request-relative
```

### Whole-field phases

Direction is checked first: disallowed accesses are filled or ignored
without a step or scratch. Regions yield the intersection once. Manual
whole fields (per element) follow:

| Request | Step | Action |
| --- | --- | --- |
| Full read | Read | Target writes directly to the destination |
| Partial read | Read into scratch | Copy `scratch[within]` to `dst[buffer]` when supplied |
| Full write | Write | Source reads directly from the input |
| Zero-extended partial write | Write from scratch | Zero the width, copy input to `scratch[within]` |
| RMW partial write, phase 1 | Read into scratch | When supplied, the write phase is ready |
| RMW partial write, phase 2 | Write from scratch | Overlay `src[buffer]` at `within`; expose the merged value |

The cursor retains the decoded part across both RMW phases (no second
lookup). Scratch is reused across fields without clearing: each RMW read
must supply the current value or the write is skipped, so stale bytes are
never observable.

Backed fields finish within one call using a local `T::Bytes`: reads
encode and deliver the requested bytes; full writes decode the input;
partial writes overlay onto the encoded stored value (RMW) or zeros, then
assign once by value. They use no cursor scratch.

### Worked example

Control `0..4` (holding `[11, 22, 33, 44]`), Channel region `4..8`, Window
region `8..4104`. An eight-byte write at 2 of `[aa, bb, 01..06]`:

| Step | Operation | Bytes |
| --- | --- | --- |
| 1 | `Read(Control)` | Device supplies the old value |
| 2 | `Write(Control)` | `[11, 22, aa, bb]` |
| 3 | `Write(Channel)` | Offset 0, input `2..6` |
| 4 | `Write(Window)` | Offset 0, input `6..8` |

A two-byte write at 5 yields one Channel write at relative offset 1; the
child performs its own RMW on each of its partial fields. A 512-byte read
at 40 yields one Window read at offset 32 lending exactly 512 bytes.

## Implementation constraints

- Workspace: `boreah` (runtime, re-exports `reg_block`) and
  `boreah-macros`. Consumers depend on `boreah` only; end-to-end tests
  live in `boreah`.
- `forbid(unsafe_code)` in both crates and in generated code. Static
  dispatch, no heap allocation, no runtime layout construction.
- Checked arithmetic and slicing for request inputs. Guest-controlled
  offsets, lengths and contents never panic when backing and conversion
  implementations uphold their contracts. Caller contract violations
  (wrong slice lengths) panic like `copy_from_slice`.
- Runtime and generated code use `core`; the runtime is `no_std`. Stable
  Rust.
- Device-specific offset and size expectations belong in consumer tests.

## Test coverage

- **Decoding:** every subrange of padded, packed, aligned and contiguous
  layouts against a byte map; indexed arrays (literal, aliased, const
  expressions); padding coalescing and zero-byte gaps; const-context
  lookup; one lookup arm per array.
- **Whole fields:** native-order model across partial, full and crossing
  requests; RMW and zero extension with nonzero scratch; skipped RMW reads;
  `is_rmw`; unaligned packed fields; consumer newtypes including a
  big-endian wrapper; width-mismatch rejection; byte-only fields; caller
  length panics.
- **Directions:** block and field defaults, overrides, fill inheritance,
  write-only regions, lazy automatic spans and early stops.
- **Regions and nesting:** exact views, nonzero child offsets, nested
  reads and writes, child containment, preserved backing types.
- **Requests:** each index type at its limits, `_len` forms, custom
  backings with instrumented in-range transfers, rejected requests
  transferring nothing, remainders (exact end, straddling, outside,
  rebasing, unrepresentable host offsets).
- **Coverage:** tracked vs untracked equivalence, skipped and ignored
  handles, nested and repeated marks, raw-slice acknowledgment,
  `AlreadyTracked` precedence without clearing.
- **Backed:** agreement with manual execution, notifications (order,
  same-value stores, partial RMW, stop and resume), `apply` with
  remainders, zero scratch for automatic fields.
- **API:** Debug without buffer access or `Debug` bounds, `Send`/`Sync`,
  name overrides and collisions, module and private placement (hidden
  layout, relative paths, opaque arrays), `private_interfaces`,
  whole-block `cfg`, and compile-fail cases for invalid declarations and
  borrow misuse (`tests/compile_fail.md`).
