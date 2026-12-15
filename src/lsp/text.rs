//! Chumsky spans are UTF-8 byte offsets. LSP columns count UTF-16 code units.
use lsp_types::{Position, Range, TextDocumentContentChangeEvent};
use opt_cells::error::Span;

pub struct Source {
    pub text: String,
    lines: Vec<usize>,
}

impl Source {
    pub fn new(text: String) -> Self {
        let mut lines = vec![0];
        let bytes = text.as_bytes();
        for (i, &b) in bytes.iter().enumerate() {
            if b == b'\n' || (b == b'\r' && bytes.get(i + 1) != Some(&b'\n')) {
                lines.push(i + 1);
            }
        }
        Self { text, lines }
    }

    pub fn line_span(&self, line: usize) -> Option<Span> {
        let start = *self.lines.get(line)?;
        let end = self.lines.get(line + 1).copied().unwrap_or(self.text.len());
        let content = self.text[start..end].trim_end_matches(['\r', '\n']);
        Some(Span::new(start, start + content.len()))
    }

    pub fn offset(&self, pos: Position) -> Option<usize> {
        let line = self.line_span(pos.line as usize)?;
        let content = &self.text[line.as_range()];
        let mut left = pos.character as usize;
        for (i, ch) in content.char_indices() {
            if left == 0 {
                return Some(line.start + i);
            }
            left = left.checked_sub(ch.len_utf16())?;
        }
        // LSP specifies clamping columns past the end of a line.
        Some(line.end)
    }

    fn position(&self, offset: usize) -> Position {
        let line = self.lines.partition_point(|&start| start <= offset) - 1;
        let prefix = &self.text[self.lines[line]..offset];
        Position::new(
            line as u32,
            prefix.trim_end_matches('\r').encode_utf16().count() as u32,
        )
    }

    pub fn range(&self, span: Span) -> Range {
        Range::new(self.position(span.start), self.position(span.end))
    }

    /// Each change applies to the preceding result. Commit only a complete batch.
    pub fn changed(&self, changes: Vec<TextDocumentContentChangeEvent>) -> Option<Self> {
        let mut next: Option<Self> = None;
        for edit in changes {
            let text = if let Some(range) = edit.range {
                let src = next.as_ref().unwrap_or(self);
                let start = src.offset(range.start)?;
                let end = src.offset(range.end)?;
                if start > end {
                    return None;
                }
                let mut text = next
                    .take()
                    .map_or_else(|| self.text.clone(), |src| src.text);
                text.replace_range(start..end, &edit.text);
                text
            } else {
                edit.text
            };
            next = Some(Self::new(text));
        }
        next
    }
}
