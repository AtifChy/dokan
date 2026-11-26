use std::io;

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use super::events::{PowerShellErrorRecord, PowerShellMessageLevel};

pub(super) const PROTOCOL_VERSION: u32 = 1;
pub(super) const MAX_FRAME_BYTES: usize = 64 * 1024;

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(super) enum Request<'a> {
    HelperReply {
        id: u64,
        call_id: u64,
        value: serde_json::Value,
        error: Option<String>,
    },
    Run {
        id: u64,
        phase: &'a str,
        capture_output: bool,
    },
    Shutdown {
        id: u64,
    },
    Environment {
        id: u64,
    },
    Notes {
        id: u64,
    },
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Response {
    Helper {
        id: u64,
        call_id: u64,
        action: Box<super::PowerShellHelperAction>,
    },
    Hook {
        id: u64,
        running: bool,
    },
    HookOutput {
        id: u64,
        text: String,
        truncated: bool,
    },
    Notes {
        id: u64,
        text: String,
        truncated: bool,
    },
    Hello {
        protocol: u32,
        nonce: String,
        edition: String,
        version: String,
        pointer_bits: u32,
    },
    Complete {
        id: u64,
    },
    Failed {
        id: u64,
        error: Box<PowerShellErrorRecord>,
    },
    Message {
        id: u64,
        level: PowerShellMessageLevel,
        text: String,
        truncated: bool,
    },
    Error {
        id: u64,
        error: PowerShellErrorRecord,
    },
    Bye {
        id: u64,
    },
}

#[derive(Debug, thiserror::Error)]
pub(super) enum FrameError {
    #[error("control frame I/O failed: {0}")]
    Io(#[from] io::Error),
    #[error("control frame must contain 1 to 65536 bytes")]
    Length,
    #[error("invalid control frame: {0}")]
    Json(#[from] serde_json::Error),
}

pub(super) async fn read<T: DeserializeOwned>(
    stream: &mut (impl AsyncRead + Unpin),
) -> Result<T, FrameError> {
    Ok(read_counted(stream).await?.0)
}

pub(super) async fn read_counted<T: DeserializeOwned>(
    stream: &mut (impl AsyncRead + Unpin),
) -> Result<(T, usize), FrameError> {
    let size = stream.read_u32_le().await? as usize;
    if size == 0 || size > MAX_FRAME_BYTES {
        return Err(FrameError::Length);
    }
    let mut bytes = vec![0; size];
    stream.read_exact(&mut bytes).await?;
    Ok((serde_json::from_slice(&bytes)?, size + size_of::<u32>()))
}

pub(super) async fn write(
    stream: &mut (impl AsyncWrite + Unpin),
    frame: &impl Serialize,
) -> Result<(), FrameError> {
    let bytes = serde_json::to_vec(frame)?;
    if bytes.is_empty() || bytes.len() > MAX_FRAME_BYTES {
        return Err(FrameError::Length);
    }
    stream.write_u32_le(bytes.len() as u32).await?;
    stream.write_all(&bytes).await?;
    stream.flush().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn invalid_lengths_are_rejected_without_reading_the_body() {
        for size in [0_u32, MAX_FRAME_BYTES as u32 + 1, u32::MAX] {
            let bytes = size.to_le_bytes();
            assert!(matches!(
                read::<Response>(&mut bytes.as_slice()).await,
                Err(FrameError::Length)
            ));
        }
    }

    #[tokio::test]
    async fn fragmented_frames_are_read_exactly_and_invalid_messages_fail() {
        let (mut writer, mut reader) = tokio::io::duplex(1);
        let send = async {
            for byte in (br#"{"type":"complete","id":7}"#.len() as u32)
                .to_le_bytes()
                .iter()
                .chain(br#"{"type":"complete","id":7}"#)
            {
                writer.write_all(&[*byte]).await.unwrap();
            }
        };
        let (_, response) = tokio::join!(send, read::<Response>(&mut reader));
        assert!(matches!(response.unwrap(), Response::Complete { id: 7 }));
        for body in [
            br#"{"type":"unknown"}"#.as_slice(),
            br#"{"type":"complete","id":7,"extra":true}"#,
            b"\xff",
            b"{",
        ] {
            let mut bytes = (body.len() as u32).to_le_bytes().to_vec();
            bytes.extend_from_slice(body);
            assert!(matches!(
                read::<Response>(&mut bytes.as_slice()).await,
                Err(FrameError::Json(_))
            ));
        }
    }

    #[tokio::test]
    async fn truncated_frames_fail_and_request_serialization_has_a_bounded_length() {
        let mut bytes = 10_u32.to_le_bytes().to_vec();
        bytes.extend_from_slice(b"{}");
        assert!(matches!(
            read::<Response>(&mut bytes.as_slice()).await,
            Err(FrameError::Io(_))
        ));
        let mut output = Vec::new();
        write(
            &mut output,
            &Request::Run {
                id: 1,
                phase: "pre_install",
                capture_output: false,
            },
        )
        .await
        .unwrap();
        assert_eq!(
            &output[4..],
            br#"{"type":"run","id":1,"phase":"pre_install","capture_output":false}"#
        );
    }

    #[tokio::test]
    async fn diagnostic_frame_accounting_counts_utf8_bytes_and_the_length_header() {
        let body = r#"{"type":"message","id":7,"level":"warn","text":"日本語","truncated":false}"#
            .as_bytes();
        let mut bytes = (body.len() as u32).to_le_bytes().to_vec();
        bytes.extend_from_slice(body);
        let (response, count) = read_counted::<Response>(&mut bytes.as_slice())
            .await
            .unwrap();
        assert_eq!(count, bytes.len());
        assert!(
            matches!(response, Response::Message { id: 7, level: PowerShellMessageLevel::Warn, text, truncated: false } if text == "日本語")
        );
    }
}
