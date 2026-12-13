// A stored period register and a read-only register that clears on read.
use boreah::{Request, RequestError, Step, reg_block};

#[reg_block(backed)]
#[repr(C)]
struct Timer {
    period: u32,
    #[reg(read_only, notify(read))]
    events: u32,
}

impl Timer {
    fn emulate(&mut self, request: Request<'_>) {
        let mut cursor = Timer::access(request);
        assert!(!cursor.has_remainder());
        while let Some(step) = cursor.next_with(self) {
            match step {
                // The guest has received the requested bytes at this point.
                Step::Notify(TimerNotify::EventsRead) => self.events = 0,
            }
        }
    }
}

fn main() -> Result<(), RequestError> {
    let mut timer = Timer {
        period: 0,
        events: 3,
    };
    timer.emulate(Request::write(0, &50u32.to_ne_bytes())?);

    let mut dst = [0; Timer::SIZE];
    timer.emulate(Request::read(0, &mut dst)?);
    assert_eq!(&dst[..4], &50u32.to_ne_bytes());
    assert_eq!(&dst[4..], &3u32.to_ne_bytes());
    assert_eq!(timer.events, 0);
    Ok(())
}
