use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{TerminalAttachmentId, TerminalId, TerminalSize};

const MAGIC: [u8; 4] = *b"HTWS";
const HEADER_LEN: usize = 36;
pub const TERMINAL_WEB_PROTOCOL_VERSION: u16 = 4;
pub const MAX_TERMINAL_WEB_PAYLOAD_BYTES: usize = 256 * 1024;
pub const MAX_TERMINAL_TITLE_BYTES: usize = 256;
pub const MAX_TERMINAL_CWD_BYTES: usize = 512;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TerminalWebClientControl {
    Hello {
        protocol_version: u16,
        session_id: u16,
        attachment_id: Option<TerminalAttachmentId>,
        after_sequence: u64,
        size: TerminalSize,
        cwd: Option<PathBuf>,
        /// Requests that Rust resolve the foreground process directory of an
        /// existing desktop Terminal. The renderer supplies only the desktop
        /// session identity, never the inherited path.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        inherit_session_id: Option<u16>,
    },
    Resize {
        generation: u64,
        size: TerminalSize,
    },
    /// Untrusted, display-only metadata projected from terminal escape
    /// sequences. The gateway never uses these values to open files, choose a
    /// process directory, or grant authority.
    Metadata {
        revision: u64,
        title: Option<String>,
        cwd: Option<String>,
    },
    Close,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TerminalWebServerControl {
    Ready {
        protocol_version: u16,
        attachment_id: TerminalAttachmentId,
        terminal_id: TerminalId,
        next_input_sequence: u64,
        resize_generation: u64,
        metadata_revision: u64,
    },
    Exited {
        exit_code: Option<u32>,
        signal: Option<String>,
    },
    Error {
        code: String,
        message: String,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TerminalWebBinaryFrame {
    Input {
        sequence: u64,
        bytes: Vec<u8>,
    },
    Output {
        sequence: u64,
        bytes: Vec<u8>,
    },
    Snapshot {
        base_sequence: u64,
        next_sequence: u64,
        total_bytes: u64,
        bytes: Vec<u8>,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
enum BinaryKind {
    Input = 1,
    Output = 2,
    Snapshot = 3,
}

impl TryFrom<u8> for BinaryKind {
    type Error = TerminalWebError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::Input),
            2 => Ok(Self::Output),
            3 => Ok(Self::Snapshot),
            other => Err(TerminalWebError::UnknownFrameKind(other)),
        }
    }
}

#[derive(Debug, Error, Eq, PartialEq)]
pub enum TerminalWebError {
    #[error("terminal web frame is shorter than its fixed header")]
    TruncatedFrame,
    #[error("invalid terminal web frame magic")]
    InvalidMagic,
    #[error("unsupported terminal web protocol version {0}")]
    UnsupportedVersion(u16),
    #[error("unknown terminal web frame kind {0}")]
    UnknownFrameKind(u8),
    #[error("terminal web frame has unsupported flags {0}")]
    UnsupportedFlags(u8),
    #[error("terminal web payload length {actual} exceeds maximum {maximum}")]
    PayloadTooLarge { actual: usize, maximum: usize },
    #[error("terminal web frame declares {declared} payload bytes but carries {actual}")]
    PayloadLengthMismatch { declared: usize, actual: usize },
    #[error("terminal web {kind} frame contains non-zero unused metadata")]
    UnexpectedMetadata { kind: &'static str },
}

pub fn encode_terminal_web_binary(
    frame: &TerminalWebBinaryFrame,
) -> Result<Vec<u8>, TerminalWebError> {
    match frame {
        TerminalWebBinaryFrame::Input { sequence, bytes } => {
            encode_terminal_web_frame(BinaryKind::Input, *sequence, 0, 0, bytes)
        }
        TerminalWebBinaryFrame::Output { sequence, bytes } => {
            encode_terminal_web_output(*sequence, bytes)
        }
        TerminalWebBinaryFrame::Snapshot {
            base_sequence,
            next_sequence,
            total_bytes,
            bytes,
        } => encode_terminal_web_snapshot(*base_sequence, *next_sequence, *total_bytes, bytes),
    }
}

/// Encodes an authority-owned PTY output slice directly into its WebSocket
/// frame. Callers retaining output in `Arc<[u8]>` do not need an intermediate
/// `Vec<u8>` allocation and copy.
pub fn encode_terminal_web_output(
    sequence: u64,
    bytes: &[u8],
) -> Result<Vec<u8>, TerminalWebError> {
    encode_terminal_web_frame(BinaryKind::Output, sequence, 0, 0, bytes)
}

pub fn encode_terminal_web_snapshot(
    base_sequence: u64,
    next_sequence: u64,
    total_bytes: u64,
    bytes: &[u8],
) -> Result<Vec<u8>, TerminalWebError> {
    encode_terminal_web_frame(
        BinaryKind::Snapshot,
        base_sequence,
        next_sequence,
        total_bytes,
        bytes,
    )
}

fn encode_terminal_web_frame(
    kind: BinaryKind,
    primary: u64,
    secondary: u64,
    total_bytes: u64,
    bytes: &[u8],
) -> Result<Vec<u8>, TerminalWebError> {
    if bytes.len() > MAX_TERMINAL_WEB_PAYLOAD_BYTES {
        return Err(TerminalWebError::PayloadTooLarge {
            actual: bytes.len(),
            maximum: MAX_TERMINAL_WEB_PAYLOAD_BYTES,
        });
    }

    let mut encoded = Vec::with_capacity(HEADER_LEN + bytes.len());
    encoded.extend_from_slice(&MAGIC);
    encoded.extend_from_slice(&TERMINAL_WEB_PROTOCOL_VERSION.to_be_bytes());
    encoded.push(kind as u8);
    encoded.push(0);
    encoded.extend_from_slice(&primary.to_be_bytes());
    encoded.extend_from_slice(&secondary.to_be_bytes());
    encoded.extend_from_slice(&total_bytes.to_be_bytes());
    encoded.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    encoded.extend_from_slice(bytes);
    Ok(encoded)
}

pub fn decode_terminal_web_binary(
    bytes: &[u8],
) -> Result<TerminalWebBinaryFrame, TerminalWebError> {
    if bytes.len() < HEADER_LEN {
        return Err(TerminalWebError::TruncatedFrame);
    }
    if bytes[..4] != MAGIC {
        return Err(TerminalWebError::InvalidMagic);
    }
    let version = u16::from_be_bytes([bytes[4], bytes[5]]);
    if version != TERMINAL_WEB_PROTOCOL_VERSION {
        return Err(TerminalWebError::UnsupportedVersion(version));
    }
    let kind = BinaryKind::try_from(bytes[6])?;
    if bytes[7] != 0 {
        return Err(TerminalWebError::UnsupportedFlags(bytes[7]));
    }
    let primary = read_u64(bytes, 8);
    let secondary = read_u64(bytes, 16);
    let total_bytes = read_u64(bytes, 24);
    let declared = u32::from_be_bytes(bytes[32..36].try_into().expect("fixed slice")) as usize;
    if declared > MAX_TERMINAL_WEB_PAYLOAD_BYTES {
        return Err(TerminalWebError::PayloadTooLarge {
            actual: declared,
            maximum: MAX_TERMINAL_WEB_PAYLOAD_BYTES,
        });
    }
    let payload = &bytes[HEADER_LEN..];
    if declared != payload.len() {
        return Err(TerminalWebError::PayloadLengthMismatch {
            declared,
            actual: payload.len(),
        });
    }

    match kind {
        BinaryKind::Input => {
            require_unused_metadata("input", secondary, total_bytes)?;
            Ok(TerminalWebBinaryFrame::Input {
                sequence: primary,
                bytes: payload.to_vec(),
            })
        }
        BinaryKind::Output => {
            require_unused_metadata("output", secondary, total_bytes)?;
            Ok(TerminalWebBinaryFrame::Output {
                sequence: primary,
                bytes: payload.to_vec(),
            })
        }
        BinaryKind::Snapshot => Ok(TerminalWebBinaryFrame::Snapshot {
            base_sequence: primary,
            next_sequence: secondary,
            total_bytes,
            bytes: payload.to_vec(),
        }),
    }
}

fn read_u64(bytes: &[u8], offset: usize) -> u64 {
    u64::from_be_bytes(bytes[offset..offset + 8].try_into().expect("fixed slice"))
}

fn require_unused_metadata(
    kind: &'static str,
    secondary: u64,
    total_bytes: u64,
) -> Result<(), TerminalWebError> {
    if secondary == 0 && total_bytes == 0 {
        Ok(())
    } else {
        Err(TerminalWebError::UnexpectedMetadata { kind })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binary_frames_round_trip_without_json_or_base64() {
        let frames = [
            TerminalWebBinaryFrame::Input {
                sequence: 9,
                bytes: b"printf terminal\\n".to_vec(),
            },
            TerminalWebBinaryFrame::Output {
                sequence: 17,
                bytes: vec![0x1b, b'[', b'3', b'2', b'm'],
            },
            TerminalWebBinaryFrame::Snapshot {
                base_sequence: 4,
                next_sequence: 99,
                total_bytes: 16_384,
                bytes: b"bounded transcript tail".to_vec(),
            },
        ];

        for frame in frames {
            let encoded = encode_terminal_web_binary(&frame).expect("encode");
            assert_eq!(decode_terminal_web_binary(&encoded).expect("decode"), frame);
        }
    }

    #[test]
    fn input_frame_matches_the_browser_golden_vector() {
        let encoded = encode_terminal_web_binary(&TerminalWebBinaryFrame::Input {
            sequence: 42,
            bytes: vec![0, 27, 255],
        })
        .expect("encode");
        let hex = encoded
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();

        assert_eq!(
            hex,
            "4854575300040100000000000000002a0000000000000000000000000000000000000003001bff"
        );
    }

    #[test]
    fn borrowed_output_and_snapshot_encoders_match_owned_frames() {
        let output = b"\x1b[32mready\x1b[0m";
        assert_eq!(
            encode_terminal_web_output(17, output).expect("borrowed output"),
            encode_terminal_web_binary(&TerminalWebBinaryFrame::Output {
                sequence: 17,
                bytes: output.to_vec(),
            })
            .expect("owned output"),
        );

        let tail = b"bounded transcript tail";
        assert_eq!(
            encode_terminal_web_snapshot(4, 99, 16_384, tail).expect("borrowed snapshot"),
            encode_terminal_web_binary(&TerminalWebBinaryFrame::Snapshot {
                base_sequence: 4,
                next_sequence: 99,
                total_bytes: 16_384,
                bytes: tail.to_vec(),
            })
            .expect("owned snapshot"),
        );
    }

    #[test]
    fn declared_payload_length_must_match_the_websocket_message() {
        let mut encoded = encode_terminal_web_binary(&TerminalWebBinaryFrame::Output {
            sequence: 1,
            bytes: b"abc".to_vec(),
        })
        .expect("encode");
        encoded[35] = 2;

        assert_eq!(
            decode_terminal_web_binary(&encoded).expect_err("must reject mismatched payload"),
            TerminalWebError::PayloadLengthMismatch {
                declared: 2,
                actual: 3,
            }
        );
    }

    #[test]
    fn client_hello_cannot_choose_a_program_or_environment() {
        let hello = TerminalWebClientControl::Hello {
            protocol_version: TERMINAL_WEB_PROTOCOL_VERSION,
            session_id: 7,
            attachment_id: None,
            after_sequence: 0,
            size: TerminalSize::default(),
            cwd: Some(PathBuf::from("/tmp/project")),
            inherit_session_id: Some(3),
        };
        let value = serde_json::to_value(hello).expect("serialize");

        assert_eq!(value["type"], "hello");
        assert_eq!(value["session_id"], 7);
        assert_eq!(value["inherit_session_id"], 3);
        assert!(value.get("program").is_none());
        assert!(value.get("args").is_none());
        assert!(value.get("env").is_none());
    }

    #[test]
    fn terminal_metadata_is_explicitly_display_only() {
        let metadata = TerminalWebClientControl::Metadata {
            revision: 4,
            title: Some("hyper-term — cargo test".into()),
            cwd: Some("/Users/example/ai/hyper-term".into()),
        };
        let value = serde_json::to_value(metadata).expect("serialize");

        assert_eq!(value["type"], "metadata");
        assert_eq!(value["revision"], 4);
        assert!(value.get("program").is_none());
        assert!(value.get("env").is_none());
        assert!(value.get("execute").is_none());
    }

    #[test]
    fn oversized_payload_is_rejected_before_copying() {
        let frame = TerminalWebBinaryFrame::Input {
            sequence: 1,
            bytes: vec![0; MAX_TERMINAL_WEB_PAYLOAD_BYTES + 1],
        };
        assert!(matches!(
            encode_terminal_web_binary(&frame),
            Err(TerminalWebError::PayloadTooLarge { .. })
        ));
    }
}
