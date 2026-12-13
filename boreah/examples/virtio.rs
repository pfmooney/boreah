// Legacy virtio PCI header in BAR0 with MSI-X disabled (Virtio 1.2, §4.1.4.10).
// Assumes a little-endian host to match PCI byte order.
// Device reset and queue processing are omitted.
use boreah::{Request, RequestError, Step, reg_block};

#[reg_block(backed)]
#[repr(C)]
#[derive(Default)]
struct Header {
    #[reg(read_only)]
    device_features: u32,
    driver_features: u32,
    // These two registers are a window into the selected queue.
    #[reg(manual)]
    queue_pfn: u32,
    #[reg(manual, read_only)]
    queue_size: u16,
    queue_select: u16,
    #[reg(notify(write))]
    queue_notify: u16,
    device_status: u8,
    #[reg(read_only, notify(read))]
    isr_status: u8,
}

#[derive(Default)]
struct Queue {
    address: u64,
    size: u16,
    kicks: usize,
}

struct Device {
    header: Header,
    queues: [Queue; 2],
}

impl Device {
    fn access(&mut self, request: Request<'_>) {
        let mut cursor = Header::access(request);
        assert!(!cursor.has_remainder());

        while let Some(step) = cursor.next_with(&mut self.header) {
            let selected =
                self.queues.get_mut(self.header.queue_select as usize);
            match (step, selected) {
                (Step::Notify(event), _) => self.handle_notification(event),

                // All manual fields depend on the selected queue.
                (Step::Read(read), None) => read.fill(0),
                (Step::Write(write), None) => write.ignore(),

                (Step::Read(HeaderRead::QueuePfn(out)), Some(queue)) => {
                    out.set((queue.address >> 12) as u32);
                }
                (Step::Write(HeaderWrite::QueuePfn(input)), Some(queue)) => {
                    queue.address = u64::from(input.get()) << 12;
                }
                (Step::Read(HeaderRead::QueueSize(out)), Some(queue)) => {
                    out.set(queue.size)
                }
            }
        }
    }

    fn handle_notification(&mut self, event: HeaderNotify) {
        match event {
            HeaderNotify::QueueNotifyWritten => {
                // Each write names the queue to kick, even on repeated writes.
                let index = self.header.queue_notify as usize;
                if let Some(queue) = self.queues.get_mut(index) {
                    queue.kicks += 1;
                }
            }
            HeaderNotify::IsrStatusRead => self.header.isr_status = 0,
        }
    }
}

fn main() -> Result<(), RequestError> {
    assert_eq!(Header::SIZE, 20);
    let mut device = Device {
        header: Header {
            device_features: 1,
            isr_status: 1,
            ..Header::default()
        },
        queues: [128, 256].map(|size| Queue { size, ..Queue::default() }),
    };

    // Select queue 1, read its size and set its page frame number.
    device.access(Request::write(14, &1u16.to_ne_bytes())?);
    let mut size = [0; 2];
    device.access(Request::read(12, &mut size)?);
    assert_eq!(u16::from_ne_bytes(size), 256);
    device.access(Request::write(8, &3u32.to_ne_bytes())?);
    assert_eq!(device.queues[1].address, 0x3000);
    let mut pfn = [0; 4];
    device.access(Request::read(8, &mut pfn)?);
    assert_eq!(u32::from_ne_bytes(pfn), 3);

    // A missing queue reads as zero and ignores even partial writes.
    device.access(Request::write(14, &99u16.to_ne_bytes())?);
    let mut fields = [0xff; 6];
    device.access(Request::read(8, &mut fields)?);
    assert_eq!(fields, [0; 6]);
    device.access(Request::write(9, &[0xaa])?);
    assert_eq!(device.queues[0].address, 0);
    assert_eq!(device.queues[1].address, 0x3000);

    // Notifications still work regardless of the selector.
    device.access(Request::write(16, &0u16.to_ne_bytes())?);
    device.access(Request::write(16, &0u16.to_ne_bytes())?);
    assert_eq!(device.queues[0].kicks, 2);

    // Reading the interrupt status acknowledges the pending interrupt.
    let mut isr = [0];
    device.access(Request::read(19, &mut isr)?);
    assert_eq!(isr, [1]);
    assert_eq!(device.header.isr_status, 0);
    Ok(())
}
