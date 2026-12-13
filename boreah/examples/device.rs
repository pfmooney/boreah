// A write spans the writable control register and the read-only status register.
use boreah::{Request, RequestError, Step, reg_block};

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
                Step::Write(DeviceWrite::Control(input)) => {
                    self.control = input.get()
                }
            }
        }
    }
}

fn main() -> Result<(), RequestError> {
    let mut device = Device {
        control: u16::from_ne_bytes([0x11, 0x22]),
        status: u16::from_ne_bytes([0x33, 0x44]),
    };
    device.emulate(Request::write(1, &[0xaa, 0xbb])?);

    let mut dst = [0; 4];
    device.emulate(Request::read(0, &mut dst)?);
    assert_eq!(dst, [0x11, 0xaa, 0x33, 0x44]);
    Ok(())
}
