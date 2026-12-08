//! Rows read in one pass, each column value's bytes found as it is checked
//! (#152).
//!
//! serde_json checks a borrowed `&RawValue` a second time after reading it
//! (since 1.0.157, for RUSTSEC-2026-0649 and RUSTSEC-2026-0650), which made
//! reading a row's values as `&RawValue`s scan each of them twice. The
//! decodes here read the text with [`Scan`] instead: one pass, in safe Rust,
//! that checks each value as JSON as strictly as serde_json does (the same
//! grammar: no leading zeros, no trailing commas, no control characters in
//! strings, only JSON's escapes) and knows where it ends when it reaches its
//! end, so the value's bytes are a range of the text with no step back and no
//! second read. Nothing is parsed: a number keeps its digits, a string its
//! escapes. What the scan refuses, the caller decodes typed, as before.
//!
//! A key with an escape is unescaped by serde_json (`from_slice` of the key's
//! text, quotes included). serde_json's private token, which a value read as
//! a `&RawValue` is checked for, is looked for in the whole text first:
//! [`may_hold_raw_value_token`].
//!
//! The text is checked as UTF-8 before it is scanned (by the decode of the
//! body, once; a relationship's `RowSet` is a value of that body), so the
//! scan reads bytes: outside strings it accepts ASCII only, and inside them
//! any byte but `"`, `\` and the control characters.
//!
//! Debug builds (every test) check each value the scan finds with serde_json:
//! it must read the range as one JSON value.

use std::ops::Range;

use serde::de::{Error as _, IgnoredAny};

type Error = serde_json::Error;

/// serde_json's private `RawValue` token. serde_json 1.0.157 refuses a
/// `&RawValue` holding an object key that is this token (with any of its
/// bytes written as `\u` escapes): part of its fix for RUSTSEC-2026-0649 and
/// RUSTSEC-2026-0650. [`Scan`] does not look for it, so a decode that reads
/// values with it refuses a text that may hold it instead, and the caller
/// decodes the body the old way (typed).
const RAW_VALUE_TOKEN: &str = "$serde_json::private::RawValue";

/// Whether `text` may hold [`RAW_VALUE_TOKEN`]: anywhere, not only as a key,
/// as written or with escapes. The token starts with `$`, as written or as an
/// escape, which starts with `\`: one pass over the text looks for either
/// byte, a chunk at a time, and checks the token where it finds one.
pub(crate) fn may_hold_raw_value_token(text: &[u8]) -> bool {
    const CHUNK: usize = 64;
    let mut from = 0;
    for chunk in text.chunks_exact(CHUNK) {
        // No early exit within a chunk, so that it is compared all at once.
        let candidates = chunk.iter().fold(0u8, |any, &byte| {
            any | u8::from(byte == b'$') | u8::from(byte == b'\\')
        });
        if candidates != 0 && token_between(text, from, from + CHUNK) {
            return true;
        }
        from += CHUNK;
    }
    token_between(text, from, text.len())
}

/// Whether [`RAW_VALUE_TOKEN`] starts anywhere from `from` to `to`.
fn token_between(text: &[u8], from: usize, to: usize) -> bool {
    (from..to).any(|at| matches!(text[at], b'$' | b'\\') && token_at(text, at))
}

/// Whether [`RAW_VALUE_TOKEN`] starts at `at`, each of its bytes as written
/// or as a `\uXXXX` escape (as serde_json compares it).
fn token_at(bytes: &[u8], mut at: usize) -> bool {
    for want in RAW_VALUE_TOKEN.bytes() {
        match bytes.get(at) {
            Some(b'\\') => {
                let escaped = bytes
                    .get(at + 1..at + 6)
                    .filter(|escape| escape[0] == b'u')
                    .and_then(|escape| std::str::from_utf8(&escape[1..]).ok())
                    .and_then(|hex| u16::from_str_radix(hex, 16).ok());
                if escaped != Some(u16::from(want)) {
                    return false;
                }
                at += 6;
            }
            Some(&byte) if byte == want => at += 1,
            _ => return false,
        }
    }
    true
}

/// A key of an object.
pub(crate) enum Key {
    /// The key's bytes in the text, between its quotes: it has no escape.
    Plain(Range<usize>),
    /// The key unescaped: it had an escape.
    Unescaped(String),
}

impl Key {
    /// Whether the key is `name`.
    #[inline]
    pub(crate) fn is(&self, text: &[u8], name: &str) -> bool {
        match self {
            Key::Plain(range) => text.get(range.clone()) == Some(name.as_bytes()),
            Key::Unescaped(key) => key == name,
        }
    }
}

/// How a decode stores a row's columns: the step 2 rows (`rows.rs`) keep
/// ranges of the body, the prototype rows (`raw.rs`) the leaf type of a
/// benchmark variant. A value is a byte range of the text.
pub(crate) trait Columns: Copy {
    type Row;

    fn row(self, capacity: usize) -> Self::Row;

    fn push(self, row: &mut Self::Row, name: Key, value: Range<usize>);
}

/// The capacity of a new row: a `Track` row has 9 columns, so one allocation
/// for most rows (as the serde decode had).
const ROW_CAPACITY: usize = 16;

#[cold]
#[inline(never)]
fn refuse<T>(what: &'static str) -> Result<T, Error> {
    Err(Error::custom(what))
}

/// A text read once, front to back.
pub(crate) struct Scan<'t> {
    text: &'t [u8],
    /// The offset of the next byte to read.
    at: usize,
    /// The containers open within the value being read, by their closing
    /// byte. Kept from value to value, so that it allocates once per text at
    /// most.
    open: Vec<u8>,
}

impl<'t> Scan<'t> {
    pub(crate) fn new(text: &'t [u8]) -> Self {
        Scan {
            text,
            at: 0,
            open: Vec::new(),
        }
    }

    pub(crate) fn text(&self) -> &'t [u8] {
        self.text
    }

    #[inline]
    fn peek(&self) -> Option<u8> {
        self.text.get(self.at).copied()
    }

    #[inline]
    fn skip_whitespace(&mut self) {
        while let Some(b' ' | b'\n' | b'\t' | b'\r') = self.peek() {
            self.at += 1;
        }
    }

    /// Past `byte`, after any whitespace.
    #[inline]
    pub(crate) fn expect(&mut self, byte: u8, what: &'static str) -> Result<(), Error> {
        self.skip_whitespace();
        if self.peek() == Some(byte) {
            self.at += 1;
            Ok(())
        } else {
            refuse(what)
        }
    }

    /// After a container's opening byte: past `close`, and true, when the
    /// container is empty.
    #[inline]
    pub(crate) fn empty(&mut self, close: u8) -> bool {
        self.skip_whitespace();
        if self.peek() == Some(close) {
            self.at += 1;
            true
        } else {
            false
        }
    }

    /// After an element of a container: past a `,` (true: another element
    /// follows) or the container's `close` (false).
    #[inline]
    pub(crate) fn more(&mut self, close: u8) -> Result<bool, Error> {
        self.skip_whitespace();
        match self.peek() {
            Some(b',') => {
                self.at += 1;
                Ok(true)
            }
            Some(byte) if byte == close => {
                self.at += 1;
                Ok(false)
            }
            _ => refuse("a `,` or the end of a container was expected"),
        }
    }

    /// Past `null` (true), after any whitespace; or nothing read (false).
    #[inline]
    pub(crate) fn null(&mut self) -> Result<bool, Error> {
        self.skip_whitespace();
        if self.peek() == Some(b'n') {
            self.literal(b"null")?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Past `null` (false), or past `open` (true).
    #[inline]
    pub(crate) fn null_or(&mut self, open: u8) -> Result<bool, Error> {
        if self.null()? {
            Ok(false)
        } else {
            self.expect(open, "null or a container was expected")?;
            Ok(true)
        }
    }

    /// The end of the text, after any whitespace.
    pub(crate) fn end(&mut self) -> Result<(), Error> {
        self.skip_whitespace();
        if self.at == self.text.len() {
            Ok(())
        } else {
            refuse("trailing characters")
        }
    }

    /// An object's key, after any whitespace, then its `:` and the whitespace
    /// after it: the next byte is its value's first.
    #[inline]
    pub(crate) fn key(&mut self) -> Result<Key, Error> {
        self.expect(b'"', "a key was expected")?;
        let start = self.at;
        let escaped = self.string()?;
        let key = if escaped {
            Key::Unescaped(serde_json::from_slice(&self.text[start - 1..self.at])?)
        } else {
            Key::Plain(start..self.at - 1)
        };
        self.expect(b':', "a `:` was expected")?;
        self.skip_whitespace();
        Ok(key)
    }

    /// [`Scan::key`] for a key that is not kept (within a value).
    #[inline]
    fn skip_key(&mut self) -> Result<(), Error> {
        self.expect(b'"', "a key was expected")?;
        self.string()?;
        self.expect(b':', "a `:` was expected")?;
        self.skip_whitespace();
        Ok(())
    }

    /// The rest of a string, after its opening `"`: past its closing `"`.
    /// Whether it had an escape.
    #[inline]
    fn string(&mut self) -> Result<bool, Error> {
        let mut escaped = false;
        loop {
            self.at = string_stop(self.text, self.at);
            match self.peek() {
                Some(b'"') => {
                    self.at += 1;
                    return Ok(escaped);
                }
                Some(b'\\') => {
                    escaped = true;
                    match self.text.get(self.at + 1) {
                        Some(b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't') => {
                            self.at += 2;
                        }
                        // Any four hex digits, as serde_json takes them in a
                        // value it does not parse (a lone surrogate too).
                        Some(b'u')
                            if self
                                .text
                                .get(self.at + 2..self.at + 6)
                                .is_some_and(|hex| hex.iter().all(u8::is_ascii_hexdigit)) =>
                        {
                            self.at += 6;
                        }
                        _ => return refuse("an invalid escape"),
                    }
                }
                _ => return refuse("a control character or the end of the text in a string"),
            }
        }
    }

    #[inline]
    fn literal(&mut self, word: &[u8]) -> Result<(), Error> {
        if self.text.get(self.at..self.at + word.len()) == Some(word) {
            self.at += word.len();
            Ok(())
        } else {
            refuse("an invalid literal")
        }
    }

    /// A number: `-`, then `0` or digits not starting with `0`, then a
    /// fraction and an exponent, each with at least one digit.
    #[inline]
    fn number(&mut self) -> Result<(), Error> {
        if self.peek() == Some(b'-') {
            self.at += 1;
        }
        match self.peek() {
            Some(b'0') => {
                self.at += 1;
                if self.peek().is_some_and(|byte| byte.is_ascii_digit()) {
                    return refuse("a number with a leading zero");
                }
            }
            Some(b'1'..=b'9') => {
                self.at += 1;
                self.digits();
            }
            _ => return refuse("an invalid number"),
        }
        if self.peek() == Some(b'.') {
            self.at += 1;
            if !self.digits() {
                return refuse("a fraction without digits");
            }
        }
        if let Some(b'e' | b'E') = self.peek() {
            self.at += 1;
            if let Some(b'+' | b'-') = self.peek() {
                self.at += 1;
            }
            if !self.digits() {
                return refuse("an exponent without digits");
            }
        }
        Ok(())
    }

    /// Past any digits: whether there was one.
    #[inline]
    fn digits(&mut self) -> bool {
        let start = self.at;
        while self.peek().is_some_and(|byte| byte.is_ascii_digit()) {
            self.at += 1;
        }
        self.at > start
    }

    /// One value, its first byte next (whitespace before it already read),
    /// checked as JSON and read past. Containers are followed with a stack,
    /// not recursion, so a value may nest as deep as serde_json lets a value
    /// it skips nest.
    pub(crate) fn value(&mut self) -> Result<(), Error> {
        self.open.clear();
        loop {
            match self.peek() {
                Some(b'"') => {
                    self.at += 1;
                    self.string()?;
                }
                Some(b'-' | b'0'..=b'9') => self.number()?,
                Some(b'n') => self.literal(b"null")?,
                Some(b't') => self.literal(b"true")?,
                Some(b'f') => self.literal(b"false")?,
                Some(b'[') => {
                    self.at += 1;
                    if !self.empty(b']') {
                        self.open.push(b']');
                        continue;
                    }
                }
                Some(b'{') => {
                    self.at += 1;
                    if !self.empty(b'}') {
                        self.open.push(b'}');
                        self.skip_key()?;
                        continue;
                    }
                }
                _ => return refuse("a value was expected"),
            }
            // After a value: the containers that close after it, up to the
            // next value.
            loop {
                let Some(&close) = self.open.last() else {
                    return Ok(());
                };
                if self.more(close)? {
                    if close == b'}' {
                        self.skip_key()?;
                    } else {
                        self.skip_whitespace();
                    }
                    break;
                }
                self.open.pop();
            }
        }
    }

    /// A row, after any whitespace: an object, each member a column.
    pub(crate) fn row<C: Columns>(&mut self, columns: C) -> Result<C::Row, Error> {
        self.expect(b'{', "a row was expected")?;
        let mut row = columns.row(ROW_CAPACITY);
        if !self.empty(b'}') {
            loop {
                let name = self.key()?;
                let start = self.at;
                self.value()?;
                debug_assert!(
                    is_one_value(self.text, start..self.at),
                    "the scan found a value serde_json does not read as one: {:?}",
                    String::from_utf8_lossy(&self.text[start..self.at])
                );
                columns.push(&mut row, name, start..self.at);
                if !self.more(b'}')? {
                    break;
                }
            }
        }
        Ok(row)
    }

    /// Rows, after their array's `[`.
    pub(crate) fn rows<C: Columns>(&mut self, columns: C) -> Result<Vec<C::Row>, Error> {
        let mut rows = Vec::new();
        if !self.empty(b']') {
            loop {
                rows.push(self.row(columns)?);
                if !self.more(b']')? {
                    break;
                }
            }
        }
        Ok(rows)
    }

    /// A `RowSet`, after any whitespace, for its rows only: `rows` null
    /// (`None`) or an array of rows (of two `rows`, the last, as a `Value`'s
    /// map keeps it); other members are checked and skipped.
    pub(crate) fn rowset_rows<C: Columns>(
        &mut self,
        columns: C,
    ) -> Result<Option<Vec<C::Row>>, Error> {
        self.expect(b'{', "a RowSet was expected")?;
        let mut rows = None;
        if !self.empty(b'}') {
            loop {
                if self.key()?.is(self.text, "rows") {
                    rows = if self.null_or(b'[')? {
                        Some(self.rows(columns)?)
                    } else {
                        None
                    };
                } else {
                    self.value()?;
                }
                if !self.more(b'}')? {
                    break;
                }
            }
        }
        Ok(rows)
    }
}

/// The offset of the first `"`, `\` or control character in `text` from
/// `at` on, or the text's length: eight bytes at a time (as serde_json
/// skips a string), then one at a time.
#[inline]
fn string_stop(text: &[u8], mut at: usize) -> usize {
    const ONES: u64 = u64::from_ne_bytes([1; 8]);
    const HIGHS: u64 = ONES << 7;
    while let Some(chunk) = text.get(at..at + 8) {
        let mut bytes = [0; 8];
        bytes.copy_from_slice(chunk);
        let word = u64::from_le_bytes(bytes);
        let quote = word ^ (ONES * u64::from(b'"'));
        let backslash = word ^ (ONES * u64::from(b'\\'));
        // A byte's high bit is set where it is zero (or below 0x20 for
        // `word`). Above the first such byte a borrow can set more, but the
        // lowest is always right, and only it is read.
        let stops = ((quote.wrapping_sub(ONES) & !quote)
            | (backslash.wrapping_sub(ONES) & !backslash)
            | (word.wrapping_sub(ONES * 0x20) & !word))
            & HIGHS;
        if stops != 0 {
            return at + (stops.trailing_zeros() / 8) as usize;
        }
        at += 8;
    }
    while let Some(&byte) = text.get(at) {
        if byte == b'"' || byte == b'\\' || byte < 0x20 {
            break;
        }
        at += 1;
    }
    at
}

/// Whether serde_json reads `leaf` of `text` as one JSON value.
fn is_one_value(text: &[u8], leaf: Range<usize>) -> bool {
    text.get(leaf)
        .is_some_and(|leaf| serde_json::from_slice::<IgnoredAny>(leaf).is_ok())
}

/// The rows of the `RowSet` that is all of `text` (a relationship's value),
/// as [`Scan::rowset_rows`] reads them. `text` must have been checked as
/// UTF-8: a value of a body that was, when it was decoded.
pub(crate) fn rows_of_rowset<C: Columns>(
    text: &[u8],
    columns: C,
) -> Result<Option<Vec<C::Row>>, Error> {
    let mut scan = Scan::new(text);
    let rows = scan.rowset_rows(columns)?;
    scan.end()?;
    Ok(rows)
}

/// The rows of each `RowSet` of the query response that is all of `text`
/// (the `raw` prototype's decode). `text` must have been checked as UTF-8.
#[cfg(feature = "prototype")]
pub(crate) fn rows_of_response<C: Columns>(
    text: &[u8],
    columns: C,
) -> Result<Vec<Option<Vec<C::Row>>>, Error> {
    let mut scan = Scan::new(text);
    scan.expect(b'[', "a query response was expected")?;
    let mut rowsets = Vec::with_capacity(1);
    if !scan.empty(b']') {
        loop {
            rowsets.push(scan.rowset_rows(columns)?);
            if !scan.more(b']')? {
                break;
            }
        }
    }
    scan.end()?;
    Ok(rowsets)
}
