//! Putting text on the system clipboard.
//!
//! On a local machine slickom runs the system's clipboard program (pbcopy,
//! wl-copy, xclip or xsel). Over SSH, or when none of them works, it asks the
//! terminal to set the clipboard with an OSC 52 sequence, which most
//! terminals support (iTerm2 needs it allowed in its settings; Terminal.app
//! does not support it).

use std::io::{Write, stdout};
use std::process::{Command, Stdio};

/// Copy `text` and describe how it was done, for the status bar.
pub fn copy(text: &str) -> String {
    let n = text.chars().count();
    let forced = std::env::var("SLICKOM_CLIPBOARD").is_ok_and(|v| v == "osc52");
    let remote =
        std::env::var_os("SSH_CONNECTION").is_some() || std::env::var_os("SSH_TTY").is_some();
    if !forced && !remote && programs().iter().any(|cmd| run(cmd, text)) {
        return format!("Copied {n} characters");
    }
    let mut out = stdout();
    let _ = write!(out, "\x1b]52;c;{}\x07", base64(text.as_bytes()));
    let _ = out.flush();
    format!("Sent {n} characters to the terminal's clipboard")
}

fn programs() -> Vec<&'static [&'static str]> {
    if cfg!(target_os = "macos") {
        return vec![&["pbcopy"]];
    }
    let mut v: Vec<&'static [&'static str]> = Vec::new();
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        v.push(&["wl-copy"]);
    }
    if std::env::var_os("DISPLAY").is_some() {
        v.push(&["xclip", "-selection", "clipboard"]);
        v.push(&["xsel", "--clipboard", "--input"]);
    }
    v
}

/// Run a clipboard program with `text` on its standard input.
fn run(cmd: &[&str], text: &str) -> bool {
    let Ok(mut child) = Command::new(cmd[0])
        .args(&cmd[1..])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let wrote = child
        .stdin
        .take()
        .is_some_and(|mut stdin| stdin.write_all(text.as_bytes()).is_ok());
    // xclip and wl-copy fork to keep serving the selection; the parent
    // exits at once.
    child.wait().is_ok_and(|s| s.success()) && wrote
}

fn base64(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32;
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::base64;

    #[test]
    fn base64_encoding() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64("žab\n".as_bytes()), "xb5hYgo=");
    }
}
