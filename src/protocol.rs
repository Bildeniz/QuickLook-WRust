use std::io::{self, ErrorKind};

const VERSION: u8 = 1;
pub const MAX_FRAME: usize = 4 + 2 * 32_767;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum Command {
    Toggle = 1,
    Invoke,
    Switch,
    Close,
    Reload,
    Fullscreen,
    Open,
    Forget,
    Quit,
    Settings,
    ReloadSettings,
}

#[derive(Debug, Eq, PartialEq)]
pub struct Request {
    pub command: Command,
    pub topmost: bool,
    pub pinned: bool,
    pub path: Vec<u16>,
}

impl Request {
    pub fn new(command: Command) -> Self {
        Self {
            command,
            topmost: false,
            pinned: false,
            path: Vec::new(),
        }
    }

    pub fn encode(&self) -> io::Result<Vec<u8>> {
        if self.path.len() > (MAX_FRAME - 4) / 2 || self.path.contains(&0) {
            return Err(invalid("invalid path length or embedded NUL"));
        }
        let mut frame = Vec::with_capacity(4 + self.path.len() * 2);
        frame.extend_from_slice(&[
            VERSION,
            self.command as u8,
            u8::from(self.topmost) | (u8::from(self.pinned) << 1),
            0,
        ]);
        for unit in &self.path {
            frame.extend_from_slice(&unit.to_le_bytes());
        }
        Ok(frame)
    }

    pub fn decode(frame: &[u8]) -> io::Result<Self> {
        if !(4..=MAX_FRAME).contains(&frame.len()) || !frame.len().is_multiple_of(2) {
            return Err(invalid("invalid control message length"));
        }
        if frame[0] != VERSION {
            return Err(invalid("unsupported control protocol version"));
        }
        let command = match frame[1] {
            1 => Command::Toggle,
            2 => Command::Invoke,
            3 => Command::Switch,
            4 => Command::Close,
            5 => Command::Reload,
            6 => Command::Fullscreen,
            7 => Command::Open,
            8 => Command::Forget,
            9 => Command::Quit,
            10 => Command::Settings,
            11 => Command::ReloadSettings,
            _ => return Err(invalid("unknown control command")),
        };
        if frame[2] & !3 != 0 || frame[3] != 0 {
            return Err(invalid("unsupported control flags"));
        }
        let path: Vec<u16> = frame[4..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|bytes| u16::from_le_bytes(*bytes))
            .collect();
        if path.contains(&0) {
            return Err(invalid("path includes an embedded NUL"));
        }
        if !path.is_empty()
            && !matches!(command, Command::Toggle | Command::Invoke | Command::Switch)
        {
            return Err(invalid("command does not accept a path"));
        }
        Ok(Self {
            command,
            topmost: frame[2] & 1 != 0,
            pinned: frame[2] & 2 != 0,
            path,
        })
    }
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, message)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Outcome {
    Applied,
    NoChange,
    Rejected,
    Accepted,
}

impl Outcome {
    pub fn encode(self) -> [u8; 2] {
        [VERSION, self as u8]
    }

    pub fn decode(bytes: [u8; 2]) -> io::Result<Self> {
        match bytes {
            [VERSION, 0] => Ok(Self::Applied),
            [VERSION, 1] => Ok(Self::NoChange),
            [VERSION, 2] => Ok(Self::Rejected),
            [VERSION, 3] => Ok(Self::Accepted),
            _ => Err(invalid("invalid control acknowledgment")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_preserves_even_ill_formed_utf16_paths() {
        let mut request = Request::new(Command::Toggle);
        request.topmost = true;
        request.pinned = true;
        request.path = vec![b'D'.into(), b':'.into(), 0xd800];
        assert_eq!(
            Request::decode(&request.encode().unwrap()).unwrap(),
            request
        );
    }

    #[test]
    fn rejects_unsupported_or_incomplete_records() {
        for invalid in [
            &[][..],
            &[VERSION, 1, 0, 0, 0],
            &[2, 1, 0, 0],
            &[VERSION, 1, 4, 0],
            &[VERSION, 5, 0, 0, 65, 0],
            &[VERSION, 1, 0, 0, 0, 0],
        ] {
            assert!(Request::decode(invalid).is_err());
        }
    }
}
