use serde::{Deserialize, Serialize};

/// Client -> Host messages exchanged over a dedicated `BiStreamKind::Terminal` QUIC bidirectional stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TerminalClientMessage {
    /// Start a new PTY shell session with the given initial terminal grid size.
    Open {
        cols: u16,
        rows: u16,
        /// Optional shell binary/command override; `None` uses the host OS default shell.
        shell: Option<String>,
        /// Optional initial working directory; `None` defaults to the host user's home directory.
        cwd: Option<String>,
    },
    /// Raw terminal stdin bytes (UTF-8 characters, control bytes like `\x03`, ANSI escape sequences).
    Input(Vec<u8>),
    /// Update the PTY window dimensions (`TIOCSWINSZ` / `ResizePseudoConsole`).
    Resize { cols: u16, rows: u16 },
    /// Gracefully terminate the PTY session.
    Close,
}

/// Host -> Client messages exchanged over a dedicated `BiStreamKind::Terminal` QUIC bidirectional stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TerminalHostMessage {
    /// PTY started successfully and is ready for interactive I/O.
    Ready { shell_name: String, cwd: String },
    /// Raw PTY output bytes (UTF-8 + ANSI/VT100 escape sequences).
    Output(Vec<u8>),
    /// Shell process exited normally or via signal.
    Exited { exit_code: Option<i32> },
    /// PTY creation or I/O failed (e.g., disabled by host settings or OS error).
    Error(String),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        BiStreamKind, ControlMessage, MAX_CONTROL_FRAME_BYTES, MAX_TERMINAL_FRAME_BYTES,
        SessionMode, encode_framed, read_framed,
    };

    #[tokio::test]
    async fn roundtrip_terminal_frames() {
        let client_msgs = [
            TerminalClientMessage::Open {
                cols: 120,
                rows: 36,
                shell: Some("/bin/zsh".into()),
                cwd: Some("/tmp".into()),
            },
            TerminalClientMessage::Input(b"ls -la\r".to_vec()),
            TerminalClientMessage::Resize { cols: 80, rows: 24 },
            TerminalClientMessage::Close,
        ];
        for msg in client_msgs {
            let encoded = encode_framed(&msg, MAX_TERMINAL_FRAME_BYTES).unwrap();
            let mut cur = std::io::Cursor::new(encoded);
            let decoded: TerminalClientMessage =
                read_framed(&mut cur, MAX_TERMINAL_FRAME_BYTES).await.unwrap();
            assert_eq!(msg, decoded);
        }

        let host_msgs = [
            TerminalHostMessage::Ready {
                shell_name: "zsh".into(),
                cwd: "/Users/dev".into(),
            },
            TerminalHostMessage::Output(b"\x1b[32mhello\x1b[0m\r\n".to_vec()),
            TerminalHostMessage::Exited { exit_code: Some(0) },
            TerminalHostMessage::Error("disabled".into()),
        ];
        for msg in host_msgs {
            let encoded = encode_framed(&msg, MAX_TERMINAL_FRAME_BYTES).unwrap();
            let mut cur = std::io::Cursor::new(encoded);
            let decoded: TerminalHostMessage =
                read_framed(&mut cur, MAX_TERMINAL_FRAME_BYTES).await.unwrap();
            assert_eq!(msg, decoded);
        }
    }

    #[tokio::test]
    async fn roundtrip_v3_headless_and_stream_kind() {
        assert_eq!(BiStreamKind::try_from(0x05).unwrap(), BiStreamKind::Terminal);
        assert_eq!(SessionMode::default(), SessionMode::Desktop);

        for msg in [
            ControlMessage::EnterHeadlessMode,
            ControlMessage::HeadlessModeAck {
                supports_file_transfer: true,
                supports_terminal: true,
            },
            ControlMessage::HostFeatureFlags {
                supports_headless: true,
                supports_terminal: false,
            },
            ControlMessage::VirtualDisplayState {
                supported: true,
                active: true,
                display_id: Some(77),
                reason: None,
            },
            ControlMessage::SetExclusiveVirtualDisplay {
                enabled: true,
                physical_width: 2560,
                physical_height: 1600,
                scale_factor: 2.0,
            },
        ] {
            let encoded = encode_framed(&msg, MAX_CONTROL_FRAME_BYTES).unwrap();
            let mut cur = std::io::Cursor::new(encoded);
            let decoded: ControlMessage =
                read_framed(&mut cur, MAX_CONTROL_FRAME_BYTES).await.unwrap();
            assert_eq!(msg, decoded);
        }
    }
}
