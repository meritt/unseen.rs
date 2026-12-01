use crate::policy::{MAX_INPUT_BYTES, Reason};
use crate::unicode17::{
    CATEGORY_LL, CATEGORY_LU, CATEGORY_MC, CATEGORY_MN, CATEGORY_ND, CATEGORY_NO, DIRECT_LIMIT, FLAG_WHITE_SPACE,
    Props, SCRIPT_CHEROKEE, SCRIPT_INVALID, SCRIPT_LATIN, lookup, twin_of,
};
use crate::{Code, Fragment, MAX_EDITS, Total, utf8};

/// Maximum work units for normalization in each pass, including verification.
pub const MAX_NORMALIZE_WORK: u64 = 64 * MAX_INPUT_BYTES as u64;

const CHECK_EVERY: u64 = 256;
const LOOKUP_WORK: u64 = 13;
const TWIN_WORK: u64 = 9;

type Counts = [usize; SCRIPT_CHEROKEE as usize + 1];

pub(crate) enum Output<'a> {
    Buffer(&'a mut Vec<u8>),
    Verify(Option<&'a [u8]>),
}

impl Output<'_> {
    fn write(&mut self, bytes: &[u8]) {
        match self {
            Self::Buffer(output) => output.extend_from_slice(bytes),
            Self::Verify(remaining) => {
                *remaining = remaining.and_then(|rest| rest.strip_prefix(bytes));
            }
        }
    }

    fn finish(&self) -> Result<(), Code> {
        match self {
            Self::Buffer(_) | Self::Verify(Some([])) => Ok(()),
            Self::Verify(_) => Err(Code::VerifyFailed),
        }
    }
}

#[derive(Default)]
struct PendingBytes {
    start: usize,
    tail: std::ops::Range<usize>,
    runs: usize,
    joined: Vec<u8>,
}

impl PendingBytes {
    fn push(&mut self, input: &[u8], at: usize, size: usize) {
        if self.runs == 0 {
            self.start = at;
            self.tail.start = at;
            self.runs = 1;
        } else if self.tail.end != at {
            self.joined.extend_from_slice(&input[self.tail.clone()]);
            self.tail.start = at;
            self.runs += 1;
        }
        self.tail.end = at + size;
    }

    fn bytes<'a>(&'a mut self, input: &'a [u8]) -> &'a [u8] {
        let tail = &input[self.tail.clone()];
        if self.joined.is_empty() {
            return tail;
        }
        self.joined.extend_from_slice(tail);
        &self.joined
    }

    fn clear(&mut self) {
        self.joined.clear();
        self.tail = 0..0;
        self.runs = 0;
    }
}

pub(crate) struct Normalizer<'a> {
    input: &'a [u8],
    cancel: &'a dyn Fn() -> bool,
    out: Output<'a>,
    pub ledger: Option<Ledger>,

    written: usize,
    pub work: u64,
    next_check: u64,

    space: PendingBytes,
    token: PendingBytes,
    token_ascii: bool,
    cr: Option<usize>,
}

impl<'a> Normalizer<'a> {
    pub(crate) fn new(input: &'a [u8], cancel: &'a dyn Fn() -> bool, out: Output<'a>, report: bool) -> Self {
        Normalizer {
            input,
            cancel,
            out,
            ledger: report.then(Ledger::default),
            written: 0,
            work: 0,
            next_check: 0,
            space: PendingBytes::default(),
            token: PendingBytes::default(),
            token_ascii: true,
            cr: None,
        }
    }

    pub(crate) fn write(&mut self, at: usize, end: usize) -> Result<(), Code> {
        let p = &self.input[at..end];
        let mut i = 0;
        while i < p.len() {
            self.add_work(1)?;
            let (r, size) = utf8::decode(&p[i..]);
            let (space, line) = self.whitespace(r)?;
            if line {
                self.line(r, at + i, size)?;
            } else if space {
                self.resolve_cr()?;
                self.flush_token()?;
                self.space.push(self.input, at + i, size);
            } else {
                self.resolve_cr()?;
                self.flush_space()?;
                self.token.push(self.input, at + i, size);
                self.token_ascii = self.token_ascii && size == 1;
            }
            i += size;
        }
        Ok(())
    }

    pub(crate) fn removed(&mut self, fragment: Fragment) {
        let pending = self.cr.is_some() || self.space.runs != 0 || self.token.runs != 0;
        if let Some(ledger) = &mut self.ledger {
            ledger.removed(fragment, pending);
        }
    }

    pub(crate) fn close(&mut self) -> Result<(), Code> {
        self.resolve_cr()?;
        self.flush_token()?;
        self.drop_space();
        self.out.finish()
    }

    fn whitespace(&mut self, r: u32) -> Result<(bool, bool), Code> {
        match r {
            0x20 | 0x09 => return Ok((true, false)),
            0x0A..=0x0D => return Ok((false, true)),
            0..0x80 => return Ok((false, false)),
            _ => {}
        }
        let props = self.props(r)?;
        if props.flags & FLAG_WHITE_SPACE == 0 {
            return Ok((false, false));
        }
        if matches!(r, 0x85 | 0x2028 | 0x2029) {
            return Ok((false, true));
        }
        Ok((true, false))
    }

    fn line(&mut self, r: u32, at: usize, size: usize) -> Result<(), Code> {
        self.flush_token()?;
        self.drop_space();
        if let Some(cr) = self.cr.take() {
            self.emit(b"\n")?;
            let with = if r == 0x0A { None } else { Some('\n') };
            self.report_line_break(cr, 1, with);
            if r == 0x0A {
                return Ok(());
            }
        }
        match r {
            0x0A => self.emit(b"\n"),
            0x0C => self.emit(b"\x0C"),
            0x0D => {
                self.cr = Some(at);
                Ok(())
            }
            _ => {
                self.emit(b"\n")?;
                self.report_line_break(at, size, Some('\n'));
                Ok(())
            }
        }
    }

    fn resolve_cr(&mut self) -> Result<(), Code> {
        let Some(cr) = self.cr.take() else {
            return Ok(());
        };
        self.emit(b"\n")?;
        self.report_line_break(cr, 1, Some('\n'));
        Ok(())
    }

    fn report_line_break(&mut self, at: usize, size: usize, with: Option<char>) {
        if let Some(ledger) = &mut self.ledger {
            let fragment = Fragment { start: at, end: at + size, reason: Reason::LineBreak, with };
            ledger.count(fragment.reason, 1, size);
            ledger.list(fragment);
            ledger.drain(&mut Cursor::default());
        }
    }

    fn drop_space(&mut self) {
        if self.space.runs == 0 {
            return;
        }
        let len = self.space.joined.len() + self.space.tail.len();
        let start_at = self.space.start;
        let runs = self.space.runs;
        self.space.clear();
        let Some(ledger) = &mut self.ledger else {
            return;
        };
        ledger.count(Reason::TrailingSpace, runs, len);
        let mut c = Cursor::default();
        let mut cur = 0;
        while cur < len {
            let start = ledger.skip(&mut c, start_at + cur);
            let end = ledger.queue.get(c.next).map_or(len, |f| (f.start - start_at - c.shift).min(len));
            ledger.list(Fragment { start, end: start + end - cur, reason: Reason::TrailingSpace, with: None });
            cur = end;
        }
        ledger.drain(&mut c);
    }

    fn flush_space(&mut self) -> Result<(), Code> {
        if self.space.runs == 0 {
            return Ok(());
        }
        let mut space = std::mem::take(&mut self.space);
        let emitted = self.emit(space.bytes(self.input));
        self.space = space;
        self.space.clear();
        emitted?;
        if let Some(ledger) = &mut self.ledger {
            ledger.drain(&mut Cursor::default());
        }
        Ok(())
    }

    fn flush_token(&mut self) -> Result<(), Code> {
        if self.token.runs == 0 {
            return Ok(());
        }
        let mut token = std::mem::take(&mut self.token);
        let at = token.start;
        let result = self.normalize_token(token.bytes(self.input), at);
        self.token = token;
        self.token.clear();
        self.token_ascii = true;
        result
    }

    fn normalize_token(&mut self, token: &[u8], at: usize) -> Result<(), Code> {
        let mut rewritten = None;
        if !self.token_ascii {
            rewritten = self.rewrite_words(token)?;
            let current = rewritten.as_deref().unwrap_or(token);
            if current.contains(&b'.')
                && let Some(host) = self.rewrite_host(current)?
            {
                rewritten = Some(host);
            }
        }
        let out = rewritten.as_deref().unwrap_or(token);
        self.emit(out)?;
        if let Some(ledger) = &mut self.ledger {
            let mut c = Cursor::default();
            if rewritten.is_some() {
                ledger.replacements(&mut c, token, at, out, self.cancel)?;
            }
            ledger.drain(&mut c);
        }
        Ok(())
    }

    fn rewrite_words(&mut self, t: &[u8]) -> Result<Option<Vec<u8>>, Code> {
        let mut out: Option<Vec<u8>> = None;
        let (mut copied, mut start) = (0, None);
        let mut counts: Counts = [0; SCRIPT_CHEROKEE as usize + 1];
        let mut i = 0;
        loop {
            let (mut word, mut size, mut props) = (false, 0, Props::default());
            if i < t.len() {
                (props, size, _) = self.decode(&t[i..])?;
                word = is_letter(props.category) || is_mark(props.category);
            }
            if word {
                if start.is_none() {
                    start = Some(i);
                    counts = [0; SCRIPT_CHEROKEE as usize + 1];
                }
                if is_letter(props.category) {
                    counts[usize::from(props.script)] += 1;
                }
                i += size;
                continue;
            }
            if let Some(s) = start.take() {
                let main = majority_script(&counts);
                if main != SCRIPT_INVALID {
                    let o = out.get_or_insert_with(Vec::new);
                    self.put(o, &t[copied..s])?;
                    self.replace_word(o, &t[s..i], main)?;
                    copied = i;
                }
            }
            if i == t.len() {
                break;
            }
            i += size;
        }
        self.finish(out, &t[copied..])
    }

    fn replace_word(&mut self, out: &mut Vec<u8>, word: &[u8], main: u8) -> Result<(), Code> {
        let mut i = 0;
        while i < word.len() {
            let (props, size, r) = self.decode(&word[i..])?;
            if is_letter(props.category)
                && props.script != SCRIPT_INVALID
                && props.script != main
                && let Some(twin) = self.twin(r, main)?
            {
                self.put_scalar(out, twin)?;
                i += size;
                continue;
            }
            self.put(out, &word[i..i + size])?;
            i += size;
        }
        Ok(())
    }

    fn rewrite_host(&mut self, t: &[u8]) -> Result<Option<Vec<u8>>, Code> {
        let mut out: Option<Vec<u8>> = None;
        let mut copied = 0;
        let (mut first, mut from, mut last, mut end, mut labels) = (0, None, 0, 0, 0);
        let mut i = 0;
        loop {
            let (mut label, mut size) = (false, 1);
            if i < t.len() && t[i] != b'.' {
                let (props, s, _) = self.decode(&t[i..])?;
                size = s;
                label =
                    is_letter(props.category) || is_mark(props.category) || is_number(props.category) || t[i] == b'-';
            }
            if label {
                if from.is_none() {
                    from = Some(i);
                    if labels == 0 {
                        first = i;
                    }
                }
                i += size;
                continue;
            }
            if let Some(f) = from.take() {
                labels += 1;
                (last, end) = (f, i);
                if i < t.len() && t[i] == b'.' {
                    i += 1;
                    continue;
                }
            }
            if labels >= 2 {
                copied = self.rewrite_labels(&mut out, t, copied, first, last, end)?;
            }
            labels = 0;
            if i >= t.len() {
                break;
            }
            i += size;
        }
        self.finish(out, &t[copied..])
    }

    fn rewrite_labels(
        &mut self,
        out: &mut Option<Vec<u8>>,
        t: &[u8],
        mut copied: usize,
        first: usize,
        last: usize,
        end: usize,
    ) -> Result<usize, Code> {
        let Some(top) = self.tld_script(&t[last..end])? else {
            return Ok(copied);
        };
        let mut label = first;
        while label < end {
            let stop = t[label..end].iter().position(|&b| b == b'.').map_or(end, |dot| label + dot);
            if self.label_converts(&t[label..stop], top)? {
                let o = out.get_or_insert_with(Vec::new);
                self.put(o, &t[copied..label])?;
                self.latin_label(o, &t[label..stop])?;
                copied = stop;
            }
            label = stop + 1;
        }
        Ok(copied)
    }

    fn tld_script(&mut self, tld: &[u8]) -> Result<Option<u8>, Code> {
        if tld.len() > 4 && tld[..4].eq_ignore_ascii_case(b"xn--") {
            let punycode = tld[4..].iter().all(|&b| is_ascii_letter(b) || b.is_ascii_digit() || b == b'-');
            return Ok(punycode.then_some(SCRIPT_LATIN));
        }
        let (mut top, mut letters) = (SCRIPT_INVALID, 0);
        let mut i = 0;
        while i < tld.len() {
            let (props, size, _) = self.decode(&tld[i..])?;
            if is_letter(props.category) {
                if letters == 0 {
                    top = props.script;
                } else if props.script != top {
                    top = SCRIPT_LATIN;
                }
                letters += 1;
            } else if !is_mark(props.category) {
                return Ok(None);
            }
            i += size;
        }
        Ok((letters >= 2).then_some(top))
    }

    fn label_converts(&mut self, label: &[u8], top: u8) -> Result<bool, Code> {
        let mut foreign = false;
        let mut i = 0;
        while i < label.len() {
            let (props, size, r) = self.decode(&label[i..])?;
            if is_letter(props.category) && props.script != SCRIPT_LATIN {
                if props.script == SCRIPT_INVALID || props.script == top || self.twin(r, SCRIPT_LATIN)?.is_none() {
                    return Ok(false);
                }
                foreign = true;
            }
            i += size;
        }
        Ok(foreign)
    }

    fn latin_label(&mut self, out: &mut Vec<u8>, label: &[u8]) -> Result<(), Code> {
        let mut i = 0;
        while i < label.len() {
            let (props, size, r) = self.decode(&label[i..])?;
            if is_letter(props.category) && props.script != SCRIPT_LATIN {
                let twin = self.twin(r, SCRIPT_LATIN)?.unwrap_or(r);
                self.put_scalar(out, twin)?;
            } else {
                self.put(out, &label[i..i + size])?;
            }
            i += size;
        }
        Ok(())
    }

    fn put(&self, out: &mut Vec<u8>, b: &[u8]) -> Result<(), Code> {
        if b.len() > MAX_INPUT_BYTES - self.written - out.len() {
            return Err(Code::TooLarge);
        }
        out.extend_from_slice(b);
        Ok(())
    }

    fn put_scalar(&self, out: &mut Vec<u8>, r: u32) -> Result<(), Code> {
        let c = char::from_u32(r).unwrap_or(char::REPLACEMENT_CHARACTER);
        self.put(out, c.encode_utf8(&mut [0; 4]).as_bytes())
    }

    fn finish(&self, out: Option<Vec<u8>>, rest: &[u8]) -> Result<Option<Vec<u8>>, Code> {
        let Some(mut o) = out else {
            return Ok(None);
        };
        self.put(&mut o, rest)?;
        Ok(Some(o))
    }

    fn decode(&mut self, p: &[u8]) -> Result<(Props, usize, u32), Code> {
        self.add_work(1)?;
        let (r, size) = utf8::decode(p);
        Ok((self.props(r)?, size, r))
    }

    fn props(&mut self, r: u32) -> Result<Props, Code> {
        let cost = match r {
            0..0x80 => 0,
            _ if (r as usize) < DIRECT_LIMIT => 1,
            _ => LOOKUP_WORK,
        };
        self.add_work(cost)?;
        Ok(lookup(r).unwrap_or_default())
    }

    fn twin(&mut self, r: u32, script: u8) -> Result<Option<u32>, Code> {
        self.add_work(TWIN_WORK)?;
        Ok(twin_of(r, script))
    }

    fn emit(&mut self, b: &[u8]) -> Result<(), Code> {
        if b.is_empty() {
            return Ok(());
        }
        if b.len() > MAX_INPUT_BYTES - self.written {
            return Err(Code::TooLarge);
        }
        self.written += b.len();
        self.out.write(b);
        Ok(())
    }

    fn add_work(&mut self, n: u64) -> Result<(), Code> {
        if self.work > MAX_NORMALIZE_WORK || n > MAX_NORMALIZE_WORK - self.work {
            return Err(Code::TooComplex);
        }
        self.work += n;
        if self.work < self.next_check {
            return Ok(());
        }
        self.next_check = self.work + CHECK_EVERY;
        if (self.cancel)() {
            return Err(Code::Cancelled);
        }
        Ok(())
    }
}

fn majority_script(counts: &Counts) -> u8 {
    let (mut total, mut present, mut best) = (0, 0, SCRIPT_INVALID);
    for script in SCRIPT_LATIN..=SCRIPT_CHEROKEE {
        let n = counts[usize::from(script)];
        if n == 0 {
            continue;
        }
        total += n;
        present += 1;
        if best == SCRIPT_INVALID || n > counts[usize::from(best)] {
            best = script;
        }
    }
    if present < 2 || 2 * counts[usize::from(best)] <= total {
        return SCRIPT_INVALID;
    }
    best
}

fn is_ascii_letter(b: u8) -> bool {
    (b | 0x20).is_ascii_lowercase()
}

fn is_letter(c: u8) -> bool {
    (CATEGORY_LL..=CATEGORY_LU).contains(&c)
}

fn is_mark(c: u8) -> bool {
    (CATEGORY_MC..=CATEGORY_MN).contains(&c)
}

fn is_number(c: u8) -> bool {
    (CATEGORY_ND..=CATEGORY_NO).contains(&c)
}

#[derive(Debug, Default)]
pub(crate) struct Ledger {
    pub edits: Vec<Fragment>,
    pub truncated: bool,
    pub totals: [Total; Reason::EDIT.len()],
    queue: Vec<Fragment>,
}

#[derive(Default)]
struct Cursor {
    next: usize,
    shift: usize,
}

impl Ledger {
    fn removed(&mut self, fragment: Fragment, pending: bool) {
        self.count(fragment.reason, 1, fragment.end - fragment.start);
        if !pending {
            self.list(fragment);
        } else if self.queue.len() < MAX_EDITS - self.edits.len() {
            self.queue.push(fragment);
        } else {
            self.truncated = true;
        }
    }

    fn count(&mut self, reason: Reason, spans: usize, bytes: usize) {
        if let Some(i) = Reason::EDIT.iter().position(|&r| r == reason) {
            self.totals[i].spans += spans;
            self.totals[i].bytes += bytes;
        }
    }

    fn list(&mut self, fragment: Fragment) {
        if self.edits.len() < MAX_EDITS {
            self.edits.push(fragment);
        } else {
            self.truncated = true;
        }
    }

    fn skip(&mut self, c: &mut Cursor, at: usize) -> usize {
        while let Some(&f) = self.queue.get(c.next) {
            if f.start > at + c.shift {
                break;
            }
            c.shift += f.end - f.start;
            c.next += 1;
            self.list(f);
        }
        at + c.shift
    }

    fn drain(&mut self, c: &mut Cursor) {
        for i in c.next..self.queue.len() {
            let f = self.queue[i];
            self.list(f);
        }
        self.queue.clear();
        c.next = 0;
    }

    fn replacements(
        &mut self,
        c: &mut Cursor,
        token: &[u8],
        at: usize,
        out: &[u8],
        cancel: &dyn Fn() -> bool,
    ) -> Result<(), Code> {
        let (mut ti, mut oi) = (0, 0);
        let mut next_check = CHECK_EVERY as usize;
        while ti < token.len() && oi < out.len() {
            if ti >= next_check {
                if cancel() {
                    return Err(Code::Cancelled);
                }
                next_check = ti + CHECK_EVERY as usize;
            }
            let (from, size) = utf8::decode(&token[ti..]);
            let (to, out_size) = utf8::decode(&out[oi..]);
            if from != to {
                let start = self.skip(c, at + ti);
                self.count(Reason::Homoglyph, 1, size);
                self.list(Fragment { start, end: start + size, reason: Reason::Homoglyph, with: char::from_u32(to) });
            }
            ti += size;
            oi += out_size;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verifies_each_emission_and_the_remaining_length() {
        let mut exact = Output::Verify(Some(b"abc"));
        exact.write(b"a");
        exact.write(b"bc");
        assert_eq!(exact.finish(), Ok(()));
        for (expected, actual) in [("abc", "abd"), ("a", "ab"), ("ab", "a")] {
            let mut check = Output::Verify(Some(expected.as_bytes()));
            check.write(actual.as_bytes());
            assert_eq!(check.finish(), Err(Code::VerifyFailed));
        }
    }

    #[test]
    fn reads_a_contiguous_token_and_trailing_space_in_place() {
        for input in ["жa".repeat(1 << 12), " ".repeat(1 << 12)] {
            let mut output = Vec::new();
            let mut n = Normalizer::new(input.as_bytes(), &|| false, Output::Buffer(&mut output), false);
            n.write(0, input.len()).unwrap();
            assert_eq!(n.token.joined.capacity(), 0);
            assert_eq!(n.space.joined.capacity(), 0);
            n.close().unwrap();
            assert_eq!(output, input.trim_end().as_bytes());
        }
    }

    #[test]
    fn normalization_budget_is_exact() {
        let mut output = Vec::new();
        let mut n = Normalizer::new(b"x", &|| false, Output::Buffer(&mut output), false);
        n.work = MAX_NORMALIZE_WORK - 1;
        assert_eq!(n.add_work(1), Ok(()));
        assert_eq!(n.add_work(1), Err(Code::TooComplex));
        assert_eq!(n.work, MAX_NORMALIZE_WORK);
    }

    #[test]
    fn mixed_host_normalization_fits_the_budget() {
        let unit = format!("a.{}ᎪᎪf ", "ᎪA".repeat(100));
        let work = |units| {
            let input = unit.repeat(units);
            let mut output = Vec::new();
            let mut n = Normalizer::new(input.as_bytes(), &|| false, Output::Buffer(&mut output), false);
            n.write(0, input.len()).unwrap();
            n.close().unwrap();
            n.work
        };
        let one = work(1);
        assert_eq!(work(64), 64 * one);
        assert!((one * MAX_INPUT_BYTES as u64).div_ceil(unit.len() as u64) <= MAX_NORMALIZE_WORK);
    }
}
