//! Scan whole blocks, fenced documents and unclaimed embedded spans in order.
use super::*;
type Span = (usize, usize);
struct Fence {
    character: u8,
    count: usize,
    start: usize,
}
impl Fence {
    fn open(trimmed: &str, start: usize) -> Option<Self> {
        let character @ (b'`' | b'~') = trimmed.as_bytes().first().copied()? else {
            return None;
        };
        let count = trimmed
            .bytes()
            .take_while(|byte| *byte == character)
            .count();
        let info = trimmed[count..].trim();
        (count >= 3 && (info.is_empty() || info.eq_ignore_ascii_case("json"))).then_some(Self {
            character,
            count,
            start,
        })
    }
    fn closes(&self, trimmed: &str) -> bool {
        trimmed.len() >= self.count && trimmed.bytes().all(|byte| byte == self.character)
    }
}
impl State<'_> {
    pub(super) fn text(&mut self, text: &str, block: u32) -> Result<(), ExtractionError> {
        if self.parse(text, block, 0, text.len(), TextExtractionMethod::WholeBlock)?
            || self.exhausted()
        {
            return Ok(());
        }
        self.fragments(text, block)
    }
    fn fragments(&mut self, text: &str, block: u32) -> Result<(), ExtractionError> {
        let mut claimed = Vec::new();
        let mut fence: Option<Fence> = None;
        let mut offset = 0;
        if !self.reserve("work", text.len().saturating_mul(6)) {
            return Ok(());
        }
        for line in text.split_inclusive('\n') {
            let trimmed = line.trim_matches(|c| matches!(c, ' ' | '\t' | '\r' | '\n'));
            match &fence {
                Some(open) if open.closes(trimmed) => {
                    self.fenced(text, block, (open.start, offset), &mut claimed)?;
                    fence = None;
                }
                Some(_) => {}
                None => fence = Fence::open(trimmed, offset + line.len()),
            }
            offset += line.len();
            if self.exhausted() {
                return Ok(());
            }
        }
        self.embedded(text, block, &claimed)
    }
    fn fenced(
        &mut self,
        text: &str,
        block: u32,
        (start, end): Span,
        claimed: &mut Vec<Span>,
    ) -> Result<(), ExtractionError> {
        if self.parse(text, block, start, end, TextExtractionMethod::Fence)? {
            self.push(claimed, (start, end))?;
        }
        Ok(())
    }
    fn push<T>(&mut self, items: &mut Vec<T>, value: T) -> Result<(), ExtractionError> {
        if self.reserve("allocation_bytes", 32) {
            items
                .try_reserve(1)
                .map_err(|_| ExtractionError::AllocationFailed)?;
            items.push(value);
        }
        Ok(())
    }
    fn embedded(
        &mut self,
        text: &str,
        block: u32,
        claimed: &[(usize, usize)],
    ) -> Result<(), ExtractionError> {
        let mut scanner = Scanner::default();
        let mut region = 0;
        let mut position = 0;
        while position < text.len() {
            if region < claimed.len() && position >= claimed[region].0 {
                position = claimed[region].1;
                region += 1;
                scanner.reset();
                continue;
            }
            if !self.reserve("work", 1) {
                return Ok(());
            }
            scanner.consume(self, text.as_bytes()[position], position)?;
            if self.exhausted() {
                return Ok(());
            }
            position += 1;
        }
        self.parse_spans(text, block, scanner.spans)
    }
    fn parse_spans(
        &mut self,
        text: &str,
        block: u32,
        mut spans: Vec<Span>,
    ) -> Result<(), ExtractionError> {
        let sorting_work = spans
            .len()
            .saturating_mul((usize::BITS - spans.len().leading_zeros()) as usize)
            .saturating_mul(2);
        if !self.reserve("work", sorting_work) {
            return Ok(());
        }
        spans.sort_unstable_by(|left, right| {
            left.0.cmp(&right.0).then_with(|| right.1.cmp(&left.1))
        });
        let mut enclosing_end = 0;
        for (start, end) in spans {
            if start < enclosing_end {
                continue;
            }
            if self.parse(text, block, start, end, TextExtractionMethod::Embedded)? {
                enclosing_end = end;
            }
            if self.exhausted() {
                break;
            }
        }
        Ok(())
    }
}
#[derive(Default)]
struct Scanner {
    stack: Vec<(u8, usize)>,
    spans: Vec<Span>,
    quoted: bool,
    escaped: bool,
}
impl Scanner {
    fn reset(&mut self) {
        self.quoted = false;
        self.escaped = false;
        self.stack.clear();
    }
    fn consume(
        &mut self,
        state: &mut State<'_>,
        byte: u8,
        position: usize,
    ) -> Result<(), ExtractionError> {
        if self.quoted {
            self.quoted = self.escaped || byte != b'"';
            self.escaped = !self.escaped && byte == b'\\';
            return Ok(());
        }
        match byte {
            b'"' => self.quoted = true,
            b'{' | b'[' => self.open(state, byte, position)?,
            b'}' | b']' => self.close(state, byte, position)?,
            _ => (),
        }
        Ok(())
    }
    fn open(
        &mut self,
        state: &mut State<'_>,
        byte: u8,
        position: usize,
    ) -> Result<(), ExtractionError> {
        if self.stack.len() > state.policy.limits.depth.min(state.codec.max_depth) {
            state.exhaust("depth");
            return Ok(());
        }
        state.push(&mut self.stack, (byte, position))
    }
    fn close(
        &mut self,
        state: &mut State<'_>,
        byte: u8,
        position: usize,
    ) -> Result<(), ExtractionError> {
        let Some((open, start)) = self.stack.pop() else {
            return Ok(());
        };
        if matches!((open, byte), (b'{', b'}') | (b'[', b']')) {
            state.push(&mut self.spans, (start, position + 1))?;
        } else {
            self.stack.clear();
        }
        Ok(())
    }
}
