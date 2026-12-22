//! SNBT (stringified NBT): the grammar of vanilla 26.3 `SnbtGrammar` and `TagParser`
//! (ported in `snbt/grammar.rs`), and a formatter ported from `StringTagVisitor` (`Tag::toString`).
//!
//! Supported, matching vanilla behavior:
//! - typed numeric suffixes `b/B s/S i/I l/L f/F d/D`, unsigned `u`- and signed
//!   `s`- prefixes (`5ub`, `0xFFl`), decimal/hex (`0x`)/binary (`0b`) literals,
//!   `_` digit separators (not leading/trailing), signs
//! - floats: `1.5`, `.5`, `5.`, `1e3`, `1.e3`, `5f`, `2d`; overflow to ±Infinity
//!   or NaN is rejected (`Non-finite numbers are not allowed`)
//! - `true`/`false` (case-insensitive) → `Byte` tags; `bool(x)` and `uuid("…")`
//!   builtins (`SnbtOperations`)
//! - quoted strings `'`/`"` with escapes `\b \s \t \n \f \r \\ \' \" \xHH
//!   \uHHHH \UHHHHHHHH` — the `\N{unicode name}` escape is **not** supported
//!   (Java's `Character.codePointOf` name table isn't available in Rust)
//! - compounds `{k:v,}` (trailing comma ok, keys may be quoted or unquoted,
//!   last duplicate wins, empty key rejected)
//! - lists `[a,b,]` (heterogeneous ok) and arrays `[B;…] [I;…] [L;…]`
//! - whitespace is `Character.isWhitespace` (Java), skipped before every
//!   terminal — `5 e3`, `{ a : 1 }` all parse like vanilla
//!
//! Errors are vanilla's: the first message stored at the furthest cursor of the packrat grammar, with that cursor.
//!
//! Notable vanilla quirks reproduced: `0b` → `Byte(0)` (binary branch has no
//! cut, falls back to decimal `0` + `b` suffix), `0x` → error (cut),
//! `05` → leading-zero error, `255b` → range error but `0xFFb` → `-1`
//! (unsigned hex wrap), `[B;300]` is a range error (element parsed *as* byte).

use crate::{Compound, Tag};
use std::fmt;
/// Parse failure with a byte offset into the input (brigadier-style cursor).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnbtError {
    pub pos: usize,
    pub message: String,
}

impl SnbtError {
    fn new(pos: usize, msg: impl Into<String>) -> Self {
        SnbtError { pos, message: msg.into() }
    }
}

impl fmt::Display for SnbtError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} at position {}", self.message, self.pos)
    }
}

impl std::error::Error for SnbtError {}

// ---------------------------------------------------------------------------
// Entry points
// ---------------------------------------------------------------------------

mod grammar;

/// Open `literal` rules allowed at once: the grammar recurses on the server's stack. Vanilla's `Tag.MAX_DEPTH` is 512
/// (`Tag`); the 16 MiB decode stack holds that with room to spare.
const MAX_DEPTH: usize = 512;

/// Java `Character.isWhitespace`, what `StringReader.skipWhitespace` skips. NOT `char::is_whitespace`, which also
/// counts U+00A0, U+2007 and U+202F.
fn is_java_whitespace(c: char) -> bool {
    matches!(c,
        '\t' | '\n' | '\u{0B}' | '\u{0C}' | '\r'
        | '\u{1C}'..='\u{1F}'
        | ' '
        | '\u{1680}'
        | '\u{2000}'..='\u{200A}'
        | '\u{2028}' | '\u{2029}'
        | '\u{205F}'
        | '\u{3000}')
}

/// `TagParser.parseFully`: a complete SNBT literal. Anything but whitespace after it is `Unexpected trailing data`.
pub fn parse(input: &str) -> Result<Tag, SnbtError> {
    let (tag, used) = grammar::parse_prefix(input)?;
    let rest = grammar::skip_whitespace(&input[used..]);
    if rest.is_empty() {
        Ok(tag)
    } else {
        Err(SnbtError::new(input.len() - rest.len(), "Unexpected trailing data"))
    }
}

/// The SNBT value at the start of `input` and the bytes it spans (`TagParser.parseAsArgument`): the value ends where the
/// grammar stops, so a `,`, `]` or separator after it is left to the caller.
pub fn parse_prefix(input: &str) -> Result<(Tag, usize), SnbtError> {
    grammar::parse_prefix(input)
}

/// `Grammar.parseForSuggestions` for an SNBT value at the start of `input` (`CompoundTagArgument`/`NbtTagArgument`):
/// the byte offset of the furthest error and the characters the grammar expected there, `None` when none was expected.
pub fn expected_chars(input: &str) -> Option<(usize, Vec<char>)> {
    grammar::expected_chars(input)
}

/// `TagParser.parseCompoundFully`: SNBT that must produce a compound.
pub fn parse_compound(input: &str) -> Result<Compound, SnbtError> {
    match parse(input)? {
        Tag::Compound(c) => Ok(c),
        other => Err(SnbtError::new(0, format!("expected compound tag, got {}", other.type_name()))),
    }
}

// ---------------------------------------------------------------------------
// Formatter — StringTagVisitor (compact `Tag.toString()` form)
// ---------------------------------------------------------------------------

/// Java `Float/Double.toString` — the value's shortest round-tripping decimal
/// digits, rendered plain for decimal exponents in `[-3, 6]` and as
/// `d.dddE<exp>` otherwise, always with a decimal point.
///
/// `is_float` selects the f32 code path: the digits must round-trip through
/// `f32` (`Double.toString` on an `(double)` of a float would print the
/// widened value's digits, e.g. `0.1f` as `0.10000000149011612`).
///
/// Java's `DoubleToDecimal`/`FloatToDecimal` (`jdk.internal.math`) produce the
/// correctly-rounded decimal of the *exact* binary value, not the shortest
/// round-trip one, and only then drop trailing digits while the result still
/// round-trips. Those two rules disagree in the last digit for roughly 0.2 % of
/// random bit patterns (Java rounds half-up from the exact value; shortest
/// round-trip may round the other way when the exact value sits just below the
/// midpoint), so the digits here come from Rust's correctly-rounded `{:.Ne}`
/// at the first precision that round-trips — which is what Java prints — and
/// the subnormal minimum width of `DoubleToDecimal`/`FloatToDecimal` (two
/// digits; `Float.MIN_VALUE` prints `1.4E-45`, never `1E-45`) is honoured.
pub fn java_real_str(v: f64, is_float: bool) -> String {
    if v.is_nan() {
        return "NaN".to_string();
    }
    if v.is_infinite() {
        return if v > 0.0 { "Infinity".into() } else { "-Infinity".into() };
    }
    // `DoubleTag.valueOf`/`FloatTag.valueOf` (`DoubleTag`,
    // `FloatTag`) collapse `-0.0` to the shared `ZERO` tag, so the
    // canonical form of a negative zero is positive zero.
    if v == 0.0 {
        return "0.0".into();
    }
    let neg = v < 0.0;
    let (digits, exp) = shortest_digits(v.abs(), is_float);
    let n = digits.len() as i32;
    let mut out = String::new();
    if neg {
        out.push('-');
    }
    if (-3..=6).contains(&exp) {
        // Plain notation, at least one fractional digit.
        if exp >= n - 1 {
            out.push_str(&digits);
            out.push_str(&"0".repeat((exp - n + 1) as usize));
            out.push_str(".0");
        } else if exp >= 0 {
            out.push_str(&digits[..(exp as usize) + 1]);
            out.push('.');
            out.push_str(&digits[(exp as usize) + 1..]);
        } else {
            out.push_str("0.");
            out.push_str(&"0".repeat((-exp - 1) as usize));
            out.push_str(&digits);
        }
    } else {
        // Scientific: one leading digit, a '.' and the rest (`0` when the
        // value has a single significant digit), then `E<exp>`.
        out.push(digits.as_bytes()[0] as char);
        out.push('.');
        if n > 1 {
            out.push_str(&digits[1..]);
        } else {
            out.push('0');
        }
        out.push('E');
        out.push_str(&exp.to_string());
    }
    out
}

/// The shortest decimal digit string that round-trips to `v` (magnitude), plus
/// its decimal exponent. Subnormals keep two digits, matching the
/// `FloatingDecimal`/`DoubleToDecimal` fast paths that render a single-digit
/// subnormal as `1.4E-45` at 3 extra digits of precision.
fn shortest_digits(v: f64, is_float: bool) -> (String, i32) {
    let split = |s: &str| -> (String, i32) {
        let (mant, exp) = s.split_once('e').unwrap_or((s, "0"));
        let digits: String = mant.chars().filter(|c| c.is_ascii_digit()).collect();
        (digits, exp.parse().unwrap_or(0))
    };
    if is_float {
        let f = v as f32;
        let subnormal = (f.to_bits() & 0x7f80_0000) == 0;
        let min_digits = if subnormal { 2 } else { 1 };
        // A normalized f32 needs at most 9 significant digits.
        let mut last = format!("{:.*e}", min_digits - 1, f);
        for k in min_digits..=9 {
            let s = format!("{:.*e}", k - 1, f);
            last = s.clone();
            if s.parse::<f32>().map(|x| x == f).unwrap_or(false) {
                break;
            }
        }
        split(&last)
    } else {
        let subnormal = (v.to_bits() & 0x7ff0_0000_0000_0000) == 0;
        let min_digits = if subnormal { 2 } else { 1 };
        // A normalized f64 needs at most 17 significant digits.
        let mut last = format!("{:.*e}", min_digits - 1, v);
        for k in min_digits..=17 {
            let s = format!("{:.*e}", k - 1, v);
            last = s.clone();
            if s.parse::<f64>().map(|x| x == v).unwrap_or(false) {
                break;
            }
        }
        split(&last)
    }
}

/// `SnbtGrammar.escapeControlCharacters`: `\b \t \n \f \r`, other control
/// chars < U+0020 as `\xHH` (uppercase hex).
fn escape_control(c: char) -> Option<String> {
    match c {
        '\u{8}' => Some("b".into()),
        '\t' => Some("t".into()),
        '\n' => Some("n".into()),
        '\u{C}' => Some("f".into()),
        '\r' => Some("r".into()),
        c if c < ' ' => Some(format!("x{:02X}", c as u32)),
        _ => None,
    }
}

/// `StringTag.quoteAndEscape`: the quote char is the opposite of the first
/// quote appearing in the content (default `"`); backslashes, the active quote
/// and control chars are escaped.
pub fn quote_and_escape(input: &str) -> String {
    let mut quote = '\0';
    let mut body = String::with_capacity(input.len());
    for c in input.chars() {
        if c == '\\' {
            body.push_str("\\\\");
        } else if c != '"' && c != '\'' {
            match escape_control(c) {
                Some(e) => {
                    body.push('\\');
                    body.push_str(&e);
                }
                None => body.push(c),
            }
        } else {
            if quote == '\0' {
                quote = if c == '"' { '\'' } else { '"' };
            }
            if quote == c {
                body.push('\\');
            }
            body.push(c);
        }
    }
    if quote == '\0' {
        quote = '"';
    }
    let mut result = String::with_capacity(body.len() + 2);
    result.push(quote);
    result.push_str(&body);
    result.push(quote);
    result
}

/// `StringTagVisitor.handleKeyEscape`: bare iff the key fully matches
/// `[A-Za-z._]+[A-Za-z0-9._+-]*` and isn't `true`/`false` (case-insensitive).
fn key_needs_quotes(key: &str) -> bool {
    if key.eq_ignore_ascii_case("true") || key.eq_ignore_ascii_case("false") {
        return true;
    }
    let mut it = key.chars().peekable();
    let mut any = false;
    while let Some(&c) = it.peek() {
        if c.is_ascii_alphabetic() || c == '.' || c == '_' {
            any = true;
            it.next();
        } else {
            break;
        }
    }
    if !any {
        return true;
    }
    for c in it {
        if !(c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '+' || c == '-') {
            return true;
        }
    }
    false
}

/// Java `String.compareTo` — lexicographic over UTF-16 code units.
fn utf16_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

/// Compact SNBT (`StringTagVisitor` / `Tag::toString`). Compound keys are
/// sorted in UTF-16 code-unit order (`entries.sort(comparingByKey())`).
pub fn to_snbt(tag: &Tag) -> String {
    let mut out = String::new();
    write_snbt(tag, &mut out);
    out
}

fn write_snbt(tag: &Tag, out: &mut String) {
    match tag {
        Tag::End => out.push_str("END"),
        Tag::Byte(v) => out.push_str(&format!("{v}b")),
        Tag::Short(v) => out.push_str(&format!("{v}s")),
        Tag::Int(v) => out.push_str(&v.to_string()),
        Tag::Long(v) => out.push_str(&format!("{v}L")),
        Tag::Float(v) => {
            out.push_str(&java_real_str(*v as f64, true));
            out.push('f');
        }
        Tag::Double(v) => {
            out.push_str(&java_real_str(*v, false));
            out.push('d');
        }
        Tag::ByteArray(v) => {
            out.push_str("[B;");
            for (i, b) in v.iter().enumerate() {
                if i != 0 {
                    out.push(',');
                }
                out.push_str(&format!("{b}B"));
            }
            out.push(']');
        }
        Tag::String(s) => out.push_str(&quote_and_escape(s)),
        Tag::List(list) => {
            out.push('[');
            for (i, el) in list.0.iter().enumerate() {
                if i != 0 {
                    out.push(',');
                }
                write_snbt(el, out);
            }
            out.push(']');
        }
        Tag::Compound(c) => {
            out.push('{');
            let mut entries: Vec<(&str, &Tag)> = c.iter().collect();
            entries.sort_by(|a, b| utf16_cmp(a.0, b.0));
            for (i, (k, v)) in entries.iter().enumerate() {
                if i != 0 {
                    out.push(',');
                }
                if key_needs_quotes(k) {
                    out.push_str(&quote_and_escape(k));
                } else {
                    out.push_str(k);
                }
                out.push(':');
                write_snbt(v, out);
            }
            out.push('}');
        }
        Tag::IntArray(v) => {
            out.push_str("[I;");
            for (i, n) in v.iter().enumerate() {
                if i != 0 {
                    out.push(',');
                }
                out.push_str(&n.to_string());
            }
            out.push(']');
        }
        Tag::LongArray(v) => {
            out.push_str("[L;");
            for (i, n) in v.iter().enumerate() {
                if i != 0 {
                    out.push(',');
                }
                out.push_str(&format!("{n}L"));
            }
            out.push(']');
        }
    }
}

#[cfg(test)]
mod depth_tests {
    use super::*;

    #[test]
    fn nesting_is_capped_on_a_server_stack() {
        crate::run_on_decode_stack(|| {
            // `d` opening brackets plus the leaf `1` open `d + 1` `literal` frames.
            let ok = format!("{}1{}", "[".repeat(MAX_DEPTH - 1), "]".repeat(MAX_DEPTH - 1));
            let too_deep = format!("{}1{}", "[".repeat(MAX_DEPTH), "]".repeat(MAX_DEPTH));
            assert!(parse(&ok).is_ok());
            assert!(parse(&too_deep).is_err());
            assert!(parse(&"[".repeat(100_000)).is_err());
            assert!(parse(&"{a:".repeat(100_000)).is_err());
        });
    }
}
