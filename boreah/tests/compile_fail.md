A step cannot outlive the next mutable borrow of the cursor.

```compile_fail,E0499
use boreah::{reg_block, Request, Step};
#[reg_block]
#[repr(C)]
struct Map { a: u32, b: u32 }
let mut dst = [0; 8];
let mut cursor = Map::access(Request::read(0usize, &mut dst).unwrap());
let first = cursor.next().unwrap();
let _ = cursor.next();
if let Step::Read(reg) = first { reg.fill(0); }
```

A register with a mismatched encoding may only be accessed as bytes.

```compile_fail,E0080
use boreah::{reg_block, RegisterValue, Request, Step};
#[repr(transparent)]
struct Wrong(u16);
impl RegisterValue for Wrong {
    type Bytes = [u8; 1];
    fn to_bytes(self) -> Self::Bytes { [0] }
    fn from_bytes(_: Self::Bytes) -> Self { Wrong(0) }
}
#[reg_block]
#[repr(C)]
struct Map { a: Wrong }
let mut cursor = Map::access(Request::write(0usize, &[1,2]).unwrap());
if let Some(Step::Write(MapWrite::A(input))) = cursor.next() { let _ = input.get(); }
```

Member validation runs even without a cursor.

```compile_fail,E0080
type Empty = [u32; 0];
#[boreah::reg_block]
#[repr(C)]
struct Map { #[reg(padding)] gap: Empty }
```

```compile_fail,E0080
type Empty = [(); 4];
#[boreah::reg_block]
#[repr(C)]
struct Map { #[reg(indexed, region)] data: Empty }
```

```compile_fail,E0277
#[boreah::reg_block]
#[repr(C)]
struct Map { #[reg(indexed)] data: u32 }
```

A packed layout cannot contain an aligned block, even indirectly.

```compile_fail,E0588
#[boreah::reg_block(layout = "private")]
#[repr(C, align(16))]
pub struct Child { data: u32 }
#[boreah::reg_block]
#[repr(C, packed)]
pub struct Parent { #[reg(region)] child: child::Block }
fn main() {}
```

Private placement hides both the original name and the wrapper's storage.

```compile_fail,E0412
#[boreah::reg_block(layout = "private")]
#[repr(C)]
pub struct Child { data: u32 }
fn original(_: Child) {}
fn main() {}
```

```compile_fail,E0616
#[boreah::reg_block(layout = "private")]
#[repr(C)]
pub struct Child { data: u32 }
fn inspect(block: &child::Block) { let _ = &block.inner; }
fn main() {}
```

The user's visibility lints apply to generated payloads.

```compile_fail
#![deny(private_interfaces)]
struct Hidden(u8);
#[boreah::reg_block]
#[repr(C)]
pub struct Map { value: Hidden }
fn main() {}
```

Only stored fields require Copy and RegisterValue.

```compile_fail,E0277
#[derive(Copy, Clone)]
struct Raw(u8);
#[boreah::reg_block(backed)]
#[repr(C)]
struct Map { data: Raw }
```

```compile_fail,E0277
struct Value(u8);
impl boreah::RegisterValue for Value {
    type Bytes = [u8; 1];
    fn from_bytes(bytes: [u8; 1]) -> Self { Self(bytes[0]) }
    fn to_bytes(self) -> [u8; 1] { [self.0] }
}
#[boreah::reg_block(backed)]
#[repr(C)]
struct Map { data: Value }
```

A handler cannot silently discard a manual operation, notification or exposed padding.

```compile_fail,E0599
#[boreah::reg_block(backed)]
#[repr(C)]
struct Map { #[reg(manual)] data: u16 }
let mut map = Map { data: 0 };
Map::access(boreah::Request::write(0usize, &[1]).unwrap()).apply(&mut map);
```

```compile_fail,E0599
#[boreah::reg_block(backed)]
#[repr(C)]
struct Map { #[reg(notify(write))] data: u16 }
let mut map = Map { data: 0 };
Map::access(boreah::Request::write(0usize, &[1]).unwrap()).apply(&mut map);
```

```compile_fail,E0599
#[boreah::reg_block(backed)]
#[repr(C)]
struct Map { data: u16 }
let mut map = Map { data: 0 };
Map::access(boreah::Request::write(0usize, &[1]).unwrap()).expose_padding().apply(&mut map);
```

A custom buffer's slice may cover just one chunk of the transfer.

```compile_fail,E0277
use boreah::{ByteSink, ReadRegion};
fn borrow<D: ByteSink + AsMut<[u8]>>(mut region: ReadRegion<'_, usize, D>) {
    let _ = region.bytes_mut();
}
```

```compile_fail,E0277
use boreah::{ByteSource, WritePadding};
fn borrow<S: ByteSource + AsRef<[u8]>>(padding: WritePadding<'_, usize, S>) {
    let _ = padding.bytes();
}
```

The scratch array must match the block even for a one-byte request.

```compile_fail,E0308
#[boreah::reg_block]
#[repr(C)]
struct Map { value: u32 }
let request = boreah::Request::write(0usize, &[1]).unwrap();
let _ = <Map as boreah::RegBlock>::access_with_scratch(request, &mut [0; 1]);
```

Callers cannot bypass the scratch size check through the internal constructor.

```compile_fail,E0624
#[boreah::reg_block]
#[repr(C)]
struct Map { value: u32 }
let request = boreah::Request::write(0usize, &[1]).unwrap();
let _ = boreah::Cursor::<Map, _, _, _, _>::new(request, [0; 1]);
```

Creating a cursor alone never performs a transfer.

```compile_fail
#![deny(unused_must_use)]
#[boreah::reg_block(backed)]
#[repr(C)]
struct Map { value: u16 }
fn main() {
    Map::access(boreah::Request::write(0usize, &[1, 2]).unwrap());
}
```

The active backing still constrains whether a handle can cross threads.

```compile_fail,E0277
use boreah::{ByteBuffer, ByteSource, WriteRegion};
use core::cell::Cell;

struct Source(Cell<u8>);
impl ByteBuffer for Source {
    fn len(&self) -> usize { 1 }
}
impl ByteSource for Source {
    fn read_at(&self, _: usize, dst: &mut [u8]) { dst.fill(self.0.get()); }
}
fn require_send<T: Send>() {}
fn main() {
    require_send::<WriteRegion<'_, usize, [u8], Source>>();
}
```
