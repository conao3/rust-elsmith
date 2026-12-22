use std::io::{self, BufRead, Read, Write};

use serde_json::Value;

const MAX_HEADERS: u64 = 8192;
const MAX_CONTENT: usize = 16 * 1024 * 1024;

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub(crate) fn read(input: &mut impl BufRead) -> io::Result<Option<Vec<u8>>> {
    let mut reader = input.take(MAX_HEADERS + 1);
    let mut line = Vec::new();
    let mut length = None;
    let mut content_type = false;
    loop {
        let read = reader.read_until(b'\n', &mut line)?;
        if read == 0 {
            if reader.limit() == MAX_HEADERS + 1 {
                return Ok(None);
            }
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "unexpected EOF in LSP headers",
            ));
        }
        if reader.limit() == 0 {
            return Err(invalid("LSP headers exceed maximum size"));
        }
        let Some(header) = line.strip_suffix(b"\r\n") else {
            if !line.ends_with(b"\n") {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "unexpected EOF in LSP headers",
                ));
            }
            return Err(invalid("invalid LSP header line"));
        };
        if !header.iter().all(|b| (0x20..=0x7e).contains(b)) {
            return Err(invalid("invalid LSP header line"));
        }
        if header.is_empty() {
            break;
        }
        let (name, value) = str::from_utf8(header)
            .expect("header bytes are ASCII")
            .split_once(": ")
            .ok_or_else(|| invalid("invalid LSP header field"))?;
        if name.eq_ignore_ascii_case("Content-Length") && length.is_none() {
            let size = value
                .parse::<usize>()
                .ok()
                .filter(|size| *size <= MAX_CONTENT && value.bytes().all(|b| b.is_ascii_digit()))
                .ok_or_else(|| invalid("invalid LSP content length"))?;
            length = Some(size);
        } else if name.eq_ignore_ascii_case("Content-Type") && !content_type {
            let (mime, charset) = value.split_once(';').unwrap_or((value, "charset=utf-8"));
            if !mime
                .trim()
                .eq_ignore_ascii_case("application/vscode-jsonrpc")
                || !matches!(
                    charset.trim().to_ascii_lowercase().as_str(),
                    "charset=utf-8" | "charset=utf8"
                )
            {
                return Err(invalid("unsupported LSP content type"));
            }
            content_type = true;
        } else {
            return Err(invalid("unexpected or duplicate LSP header field"));
        }
        line.clear();
    }
    let mut content = vec![0; length.ok_or_else(|| invalid("missing LSP content length"))?];
    input.read_exact(&mut content)?;
    Ok(Some(content))
}

pub(crate) fn write(output: &mut impl Write, message: &Value) -> io::Result<()> {
    let content = serde_json::to_vec(message)?;
    write!(output, "Content-Length: {}\r\n\r\n", content.len())?;
    output.write_all(&content)?;
    output.flush()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn counts_bytes_and_leaves_the_next_frame_in_place() {
        let mut frames = Vec::new();
        let messages = [json!({"text": "日本😀"}), json!(42)];
        for message in &messages {
            write(&mut frames, message).unwrap();
        }
        let mut stream = &frames[..];
        for message in messages {
            let received = read(&mut stream).unwrap().unwrap();
            assert_eq!(serde_json::from_slice::<Value>(&received).unwrap(), message);
        }
        assert!(read(&mut stream).unwrap().is_none());
    }

    #[test]
    fn rejects_broken_framing() {
        for frame in [
            "Content-Length: 0\n\n",
            "Content-Length: +2\r\n\r\n{}",
            "Content-Length: 2\r\nContent-Length: 2\r\n\r\n{}",
            "Content-Length: 2\r\n\r\n{",
            "Content-Type: application/vscode-jsonrpc; charset=utf-16\r\n\r\n",
            "\r\n\r\n",
        ] {
            assert!(read(&mut frame.as_bytes()).is_err(), "{frame:?}");
        }
    }

    #[test]
    fn distinguishes_header_eof_size_limits_and_bare_content_type() {
        for truncated in [
            "Content-Length: 2",
            "Content-Length: 2\r",
            "Content-Length: 2\r\n",
        ] {
            let err = read(&mut truncated.as_bytes()).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof, "{truncated:?}");
        }

        let oversized_header = format!(
            "Content-Type: application/vscode-jsonrpc; {}\r\nContent-Length: 2\r\n\r\n{{}}",
            "x".repeat(MAX_HEADERS as usize)
        );
        let err = read(&mut oversized_header.as_bytes()).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("exceed maximum size"), "{err}");

        let oversized_body = format!("Content-Length: {}\r\n\r\n", MAX_CONTENT + 1);
        let err = read(&mut oversized_body.as_bytes()).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("content length"), "{err}");

        let bare_content_type =
            b"Content-Type: application/vscode-jsonrpc\r\nContent-Length: 2\r\n\r\n{}";
        let payload = read(&mut &bare_content_type[..]).unwrap().unwrap();
        assert_eq!(payload, b"{}");
    }
}
