//! Reading a program's output a line at a time, with a limit on how long a line may be: a CLI
//! (`harness`) and an MCP server (`mcp`) both speak JSON lines, and neither may make this program
//! hold an endless one.

use tokio::io::AsyncBufReadExt;

/// Why a line couldn't be read.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum LineError {
    /// It was longer than the limit.
    TooLong,
    /// Reading failed; the text is for the program's owner.
    Read(String),
}

/// One line of `reader` without its newline (and `\r`), or `None` at its end. A line over `max`
/// bytes is an error: what reads it stops. A last line with no newline is a line.
pub(crate) async fn read_line(
    reader: &mut (impl AsyncBufReadExt + Unpin),
    max: usize,
) -> Result<Option<Vec<u8>>, LineError> {
    let mut line = Vec::new();
    loop {
        let buffer = reader
            .fill_buf()
            .await
            .map_err(|err| LineError::Read(format!("reading its output failed: {err}")))?;
        if buffer.is_empty() {
            return Ok((!line.is_empty()).then_some(line));
        }
        let (taken, ended) = match buffer.iter().position(|byte| *byte == b'\n') {
            Some(at) => (at + 1, true),
            None => (buffer.len(), false),
        };
        line.extend_from_slice(&buffer[..taken]);
        reader.consume(taken);
        if line.len() - usize::from(ended) > max {
            return Err(LineError::TooLong);
        }
        if ended {
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            return Ok(Some(line));
        }
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::BufReader;

    use super::*;

    async fn lines_of(bytes: &[u8], max: usize) -> Result<Vec<Vec<u8>>, LineError> {
        let mut reader = BufReader::new(bytes);
        let mut lines = Vec::new();
        while let Some(line) = read_line(&mut reader, max).await? {
            lines.push(line);
        }
        Ok(lines)
    }

    #[tokio::test]
    async fn a_line_ends_at_its_newline_and_one_over_the_limit_is_an_error() {
        let lines = lines_of(b"one\r\ntwo\n\nlast", 10).await.unwrap();
        assert_eq!(lines, [&b"one"[..], b"two", b"", b"last"]);
        assert!(lines_of(b"", 10).await.unwrap().is_empty());
        // At the limit, with its newline or without: a line. One past: an error.
        assert_eq!(lines_of(b"abcde\n", 5).await.unwrap(), [&b"abcde"[..]]);
        assert_eq!(lines_of(b"abcde", 5).await.unwrap(), [&b"abcde"[..]]);
        assert_eq!(lines_of(b"abcdef\n", 5).await, Err(LineError::TooLong));
        assert_eq!(lines_of(b"ok\nabcdef", 5).await, Err(LineError::TooLong));
    }
}
