//! The wire: length-prefixed frames on one byte stream.
//!
//! Each frame is `len: u32` (bytes after this field), `chan: u32`,
//! `kind: u8`, then the payload, all big-endian. Channel 0 is the link
//! itself (hello, ping); the relay numbers the channels it opens with odd
//! ids and quarkd with even ids, so neither side ever picks one the other
//! is using.

use std::collections::BTreeMap;

use base64::Engine;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// Bumped when frames change incompatibly.
pub const PROTOCOL: u32 = 1;
/// No frame is larger; an exec's output beyond it is an error.
pub const MAX_FRAME: usize = 16 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    /// Relay → quarkd on channel 0, first: [`Hello`].
    Hello = 1,
    /// quarkd → relay: run a command ([`ExecRequest`]).
    Exec = 2,
    /// Relay → quarkd: its outcome ([`ExecResult`]).
    ExecDone = 3,
    /// Relay → quarkd: a worker connected to the relay's listen port.
    Open = 4,
    /// Bytes on an open connection, either way.
    Data = 5,
    /// The connection ended, either way.
    Close = 6,
    Ping = 7,
    Pong = 8,
    /// quarkd → a node that dialled in: a renewed node token (UTF-8). Only
    /// sent on dial-in links, whose relays know it.
    Token = 9,
}

impl Kind {
    fn from_u8(b: u8) -> Option<Self> {
        Some(match b {
            1 => Kind::Hello,
            2 => Kind::Exec,
            3 => Kind::ExecDone,
            4 => Kind::Open,
            5 => Kind::Data,
            6 => Kind::Close,
            7 => Kind::Ping,
            8 => Kind::Pong,
            9 => Kind::Token,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub chan: u32,
    pub kind: Kind,
    pub payload: Vec<u8>,
}

impl Frame {
    pub fn new(chan: u32, kind: Kind, payload: impl Into<Vec<u8>>) -> Self {
        Self {
            chan,
            kind,
            payload: payload.into(),
        }
    }

    pub fn json<T: Serialize>(chan: u32, kind: Kind, value: &T) -> Self {
        Self::new(
            chan,
            kind,
            serde_json::to_vec(value).expect("relay messages serialize"),
        )
    }

    pub fn parse<T: for<'de> Deserialize<'de>>(&self) -> std::io::Result<T> {
        serde_json::from_slice(&self.payload).map_err(invalid)
    }
}

fn invalid(e: impl std::fmt::Display) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string())
}

/// `Ok(None)` at a clean end of stream between frames.
pub async fn read<R: AsyncRead + Unpin>(r: &mut R) -> std::io::Result<Option<Frame>> {
    let mut len = [0u8; 4];
    match r.read_exact(&mut len).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let len = u32::from_be_bytes(len) as usize;
    if !(5..=MAX_FRAME + 5).contains(&len) {
        return Err(invalid(format!("frame of {len} bytes")));
    }
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf).await?;
    let chan = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]);
    let kind = Kind::from_u8(buf[4]).ok_or_else(|| invalid(format!("frame kind {}", buf[4])))?;
    buf.drain(..5);
    Ok(Some(Frame {
        chan,
        kind,
        payload: buf,
    }))
}

pub async fn write<W: AsyncWrite + Unpin>(w: &mut W, f: &Frame) -> std::io::Result<()> {
    if f.payload.len() > MAX_FRAME {
        return Err(invalid(format!("frame of {} bytes", f.payload.len())));
    }
    let mut buf = Vec::with_capacity(9 + f.payload.len());
    buf.extend_from_slice(&((f.payload.len() + 5) as u32).to_be_bytes());
    buf.extend_from_slice(&f.chan.to_be_bytes());
    buf.push(f.kind as u8);
    buf.extend_from_slice(&f.payload);
    w.write_all(&buf).await?;
    w.flush().await
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub protocol: u32,
    pub version: String,
    /// Where workers on the machine reach quarkd: `127.0.0.1:<port>`.
    pub listen_port: u16,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecRequest {
    pub argv: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub cwd: Option<String>,
    /// Base64.
    #[serde(default)]
    pub stdin: Option<String>,
    pub timeout_ms: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecResult {
    /// Why the command did not run or its outcome is unknown; the rest is
    /// empty then.
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub code: Option<i32>,
    /// Base64.
    #[serde(default)]
    pub stdout: String,
    /// Base64.
    #[serde(default)]
    pub stderr: String,
}

pub fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

pub fn unb64(s: &str) -> std::io::Result<Vec<u8>> {
    base64::engine::general_purpose::STANDARD
        .decode(s)
        .map_err(invalid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn frames_round_trip_and_end_cleanly() {
        let mut buf = Vec::new();
        let a = Frame::new(3, Kind::Data, b"\x00\xffhello".to_vec());
        let b = Frame::json(
            0,
            Kind::Hello,
            &Hello {
                protocol: PROTOCOL,
                version: "x".into(),
                listen_port: 7,
            },
        );
        write(&mut buf, &a).await.unwrap();
        write(&mut buf, &b).await.unwrap();
        let mut r = buf.as_slice();
        assert_eq!(read(&mut r).await.unwrap(), Some(a));
        let got = read(&mut r).await.unwrap().unwrap();
        assert_eq!(got.parse::<Hello>().unwrap().listen_port, 7);
        assert_eq!(read(&mut r).await.unwrap(), None);
    }

    #[tokio::test]
    async fn garbage_is_an_error_not_a_huge_allocation() {
        let mut r: &[u8] = &[0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0, 1];
        assert!(read(&mut r).await.is_err());
        let mut r: &[u8] = &[0, 0, 0, 5, 0, 0, 0, 0, 99];
        assert!(read(&mut r).await.is_err());
    }
}
