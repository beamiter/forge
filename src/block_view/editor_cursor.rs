//! Bounded cursor observation for a settled legacy readline editor.
use jterm_runtime::terminal::{Pty, TerminalOutput};

struct CursorOnly;
impl Pty for CursorOnly {
    fn write(&self, _: &[u8]) -> Result<(), String> {
        Ok(())
    }
    fn resize(&self, _: u16, _: u16) -> Result<(), String> {
        Ok(())
    }
    fn stop(&self) {}
    fn start_reader(
        &self,
        _: impl FnMut(Vec<u8>) + 'static,
        _: impl FnOnce(jterm_runtime::exit_status::PtyExit) + 'static,
    ) -> Result<(), String> {
        Err("cursor observation has no reader".into())
    }
}

pub(super) struct EditorCursor {
    terminal: TerminalOutput<CursorOnly>,
    row_offset: i64,
    first_row: i64,
    last_row: i64,
    endpoint: (i64, i64),
    before_cr: Option<(i64, i64)>,
    escape: Vec<u8>,
    utf8: Vec<u8>,
    printed: bool,
    bytes: usize,
}
impl EditorCursor {
    #[cfg(any(test, forge_legacy_renderer))]
    pub(super) fn new(
        anchor: (i64, i64),
        endpoint: (i64, i64),
        columns: i64,
        rows: i64,
    ) -> Option<Self> {
        if columns <= 1
            || rows <= 0
            || columns.checked_mul(rows)? > 65536
            || endpoint.0 < 0
            || endpoint.0 >= columns - 1
            || endpoint.1 < anchor.1
            || endpoint.1 - anchor.1 >= rows
        {
            return None;
        }
        let terminal = TerminalOutput::new(
            CursorOnly,
            columns.try_into().ok()?,
            rows.try_into().ok()?,
            jterm_runtime::terminal::TerminalProfile::Embedded,
            |_, _| false,
        )
        .ok()?;
        terminal.handle().set_history_row_limit(4096);
        terminal
            .apply(format!("\x1b[{rows};{}H", endpoint.0 + 1).as_bytes())
            .ok()?;
        Some(Self {
            terminal,
            row_offset: endpoint.1 - (rows - 1),
            first_row: anchor.1,
            last_row: endpoint.1,
            endpoint,
            before_cr: None,
            escape: Vec::new(),
            utf8: Vec::new(),
            printed: false,
            bytes: 0,
        })
    }
    pub(super) fn finish(self) -> Option<(i64, i64)> {
        (self.escape.is_empty() && self.utf8.is_empty()).then_some(self.endpoint)
    }
    fn position(&self) -> Option<(i64, i64)> {
        self.terminal.handle().inspect(|terminal| {
            let cursor = terminal.primary_cursor_anchor()?;
            Some((
                i64::from(cursor.column),
                i64::try_from(cursor.row).ok()? + self.row_offset,
            ))
        })
    }
    pub(super) fn feed(&mut self, bytes: &[u8], submitted: bool) -> Option<(i64, i64)> {
        self.bytes = self.bytes.checked_add(bytes.len())?;
        if self.bytes > 65536 {
            return None;
        }
        for &byte in bytes {
            if !self.utf8.is_empty() && byte < 0x80 {
                return None;
            }
            if !self.escape.is_empty() || byte == 0x1b {
                self.escape.push(byte);
                if self.escape.len() > 64 {
                    return None;
                }
                if self.escape.len() == 1 {
                    continue;
                }
                if self.escape[1] != b'[' {
                    return None;
                }
                if self.escape.len() == 2 {
                    continue;
                }
                if !(0x40..=0x7e).contains(&byte) {
                    continue;
                }
                let params = &self.escape[2..self.escape.len() - 1];
                match byte {
                    b'A' | b'B' => {
                        let count = if params.is_empty() {
                            1
                        } else {
                            std::str::from_utf8(params)
                                .ok()?
                                .parse::<i64>()
                                .ok()?
                                .max(1)
                        };
                        let row = self.position()?.1;
                        if (byte == b'A' && row.checked_sub(count)? < self.first_row)
                            || (byte == b'B' && row.checked_add(count)? > self.last_row)
                        {
                            return None;
                        }
                    }
                    b'C' | b'D' | b'G' | b'K' if params.iter().all(u8::is_ascii_digit) => {}
                    b'm' if params
                        .iter()
                        .all(|byte| byte.is_ascii_digit() || matches!(byte, b';' | b':')) => {}
                    b'h' | b'l' if params == b"?2004" => {}
                    _ => return None,
                }
                self.terminal.apply(&self.escape).ok()?;
                self.escape.clear();
                if !matches!(byte, b'm' | b'h' | b'l' | b'K') {
                    self.endpoint = self.position()?;
                    self.before_cr = None;
                    self.printed = false;
                }
                continue;
            }
            match byte {
                b'\r' => {
                    self.before_cr = Some(self.position()?);
                    self.terminal.apply(&[byte]).ok()?;
                    self.printed = false;
                }
                b'\n' => {
                    let before = self.before_cr.take().unwrap_or(self.position()?);
                    self.terminal.apply(&[byte]).ok()?;
                    self.endpoint = if submitted { before } else { self.position()? };
                    self.printed = false;
                }
                0x80..=0xff => {
                    self.utf8.push(byte);
                    let text = match std::str::from_utf8(&self.utf8) {
                        Ok(text) => text,
                        Err(error) if error.error_len().is_none() && self.utf8.len() < 4 => {
                            continue
                        }
                        Err(_) => return None,
                    };
                    let character = text.chars().next()?;
                    // A detached combining/width modifier would need the old
                    // cell contents, which this cursor observation never claims.
                    if !self.printed && jterm_core::char_width::cached_char_width(character) == 0 {
                        return None;
                    }
                    self.terminal.apply(&self.utf8).ok()?;
                    self.utf8.clear();
                    self.endpoint = self.position()?;
                    self.last_row = self.last_row.max(self.endpoint.1);
                    self.before_cr = None;
                    self.printed = true;
                }
                0x08 | 0x20..=0x7e => {
                    self.terminal.apply(&[byte]).ok()?;
                    self.endpoint = self.position()?;
                    self.last_row = self.last_row.max(self.endpoint.1);
                    self.before_cr = None;
                    self.printed = byte != 0x08;
                }
                _ => return None,
            }
            if self.position()?.1 < self.first_row {
                return None;
            }
        }
        Some(self.endpoint)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn repaint_endpoint_survives_every_byte_fragment_and_accept_line_crlf() {
        let bytes = "\x1b[A\r\x1b[C\x1b[C中文 e\u{301}\x1b[K\r\n\x1b[?2004l\r".as_bytes();
        for split in 0..=bytes.len() {
            let mut cursor = EditorCursor::new((2, 5), (4, 6), 10, 21).unwrap();
            cursor.feed(&bytes[..split], true).unwrap();
            assert_eq!(
                cursor.feed(&bytes[split..], true),
                Some((8, 5)),
                "split {split}"
            );
        }
    }
    #[test]
    fn unknown_origin_and_out_of_editor_movement_retire_observation() {
        for bytes in [
            b"\x1b[H".as_slice(),
            b"\x1b[2A",
            b"\x1b[2B",
            b"\t",
            "\u{fe0f}".as_bytes(),
        ] {
            let mut cursor = EditorCursor::new((2, 5), (4, 6), 10, 21).unwrap();
            assert_eq!(cursor.feed(bytes, true), None);
        }
    }
}
