// A board delegates each part of a transfer to the channel it touches.
use boreah::{Coverage, Request, RequestError, Step, reg_block};

#[reg_block(backed)]
#[repr(C)]
struct Channel {
    count: u16,
}

#[reg_block]
#[repr(C)]
struct Board {
    #[reg(indexed, region)]
    channels: [Channel; 2],
}

impl Board {
    fn emulate(&mut self, request: Request<'_>) {
        let mut cursor = Board::access(request);
        assert!(!cursor.has_remainder());
        while let Some(step) = cursor.next() {
            match step {
                Step::Read(BoardRead::Channels(i, mut part)) => {
                    Channel::access(part.request()).apply(&mut self.channels[i]);
                }
                Step::Write(BoardWrite::Channels(i, mut part)) => {
                    Channel::access(part.request()).apply(&mut self.channels[i]);
                }
            }
        }
    }
}

fn main() -> Result<(), RequestError> {
    let mut board = Board {
        channels: [
            Channel {
                count: u16::from_ne_bytes([1, 2]),
            },
            Channel {
                count: u16::from_ne_bytes([3, 4]),
            },
        ],
    };

    // Offset 1 in the first channel, then offset 0 in the second.
    board.emulate(Request::write(1, &[5, 6])?);
    let mut dst = [0; Board::SIZE];
    let mut flags = [false; Board::SIZE];
    let mut coverage = Coverage::new(&mut flags);
    board.emulate(Request::read(0, &mut dst)?.track(&mut coverage)?);
    assert!(coverage.all_handled());
    assert_eq!(dst, [1, 5, 6, 4]);
    Ok(())
}
