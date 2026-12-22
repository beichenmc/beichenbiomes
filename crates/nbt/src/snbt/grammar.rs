//! The SNBT grammar: a port of vanilla 26.3 `SnbtGrammar` (rules and actions) and
//! `TagParser.parseAsArgument`, over the packrat error model of `util/parsing/packrat`.
//!
//! Each function keeps the order of one vanilla rule's terms, so the errors it stores are vanilla's:
//! a failed terminal stores `Expected literal …` at the cursor after its whitespace, a failed rule
//! stores its own message, a rule action stores at the cursor after the whole rule, and the reported
//! error is the first message stored at the furthest cursor (`ErrorCollector.LongestOnly`). Lookaheads
//! store nothing (`state.silent()`). Rules are not memoised: a re-run only stores duplicates of errors
//! stored earlier at the same cursor, which never changes the first one.
//!
//! `Term.cut()` is a `cut` in the rule that owns the alternative: once it is read, a failure does not
//! try the alternatives after it.
//!
//! Differences from vanilla, both outside the grammar's error text:
//! - `\N{name}` escapes are not supported: Java's `Character.codePointOf` name table is not carried
//!   here, so a name is reported as `Invalid Unicode character name`.
//! - Lone surrogate escapes (`\uD800`) are rejected: a Rust `String` cannot hold them.

use super::{is_java_whitespace, SnbtError, MAX_DEPTH};
use crate::{Compound, List, Tag};

const EXPECTED_UNQUOTED: &str = "Expected a valid unquoted string";
const EXPECTED_DECIMAL: &str = "Expected a decimal number";
const EXPECTED_HEX: &str = "Expected a hexadecimal number";
const EXPECTED_BINARY: &str = "Expected a binary number";
const LEADING_ZERO: &str = "Decimal numbers can't start with 0";
const NON_FINITE: &str = "Non-finite numbers are not allowed";
const INVALID_STRING: &str = "Invalid string contents";
const INVALID_NAME: &str = "Invalid Unicode character name";
const EMPTY_KEY: &str = "Key cannot be empty";
const INVALID_UNQUOTED_START: &str = "Unquoted strings can't start with digits 0-9, + or -";
const INVALID_ARRAY_ELEMENT: &str = "Invalid array element type";
const NON_NEGATIVE: &str = "Expected a non-negative number";
const EXPECTED_NUMBER_OR_BOOLEAN: &str = "Expected a number or a boolean";
const EXPECTED_STRING_UUID: &str = "Expected a string representing a valid UUID";
/// `snbt.parser.underscore_not_allowed` has no en_us entry (en_us spells it `undescore_not_allowed`), so the
/// client shows the key itself.
const UNDERSCORE_NOT_ALLOWED: &str = "snbt.parser.underscore_not_allowed";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Sign {
    Plus,
    Minus,
}

/// `SnbtGrammar.TypeSuffix` for integers.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum IntType {
    Byte,
    Short,
    Int,
    Long,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum FloatSuffix {
    Float,
    Double,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Base {
    Binary,
    Decimal,
    Hex,
}

/// `SnbtGrammar.IntegerSuffix`: `signed` is `Some(true)` for an `s` prefix and `Some(false)` for `u`.
#[derive(Clone, Copy)]
struct IntSuffix {
    signed: Option<bool>,
    ty: Option<IntType>,
}

/// `SnbtGrammar.IntegerLiteral`.
struct IntLit {
    sign: Sign,
    base: Base,
    digits: String,
    suffix: IntSuffix,
}

/// The typed arrays `SnbtGrammar.ArrayPrefix`: each element type and the element suffixes it allows.
#[derive(Clone, Copy)]
enum ArrayKind {
    Byte,
    Int,
    Long,
}

impl ArrayKind {
    fn default_type(self) -> IntType {
        match self {
            ArrayKind::Byte => IntType::Byte,
            ArrayKind::Int => IntType::Int,
            ArrayKind::Long => IntType::Long,
        }
    }

    fn allows(self, ty: IntType) -> bool {
        match self {
            ArrayKind::Byte => ty == IntType::Byte,
            ArrayKind::Int => matches!(ty, IntType::Int | IntType::Byte | IntType::Short),
            ArrayKind::Long => true,
        }
    }
}

/// The packrat state: the input, the cursor, and the errors stored at the furthest cursor so far
/// (`ErrorCollector.LongestOnly`).
pub(super) struct Parser<'a> {
    s: &'a str,
    pos: usize,
    furthest: Option<usize>,
    errors: Vec<String>,
    /// The characters a terminal expected at the furthest cursor (`ErrorEntry.suggestions`, `StringReaderTerms.characters`):
    /// what `Grammar.parseForSuggestions` offers there.
    suggestions: Vec<char>,
    /// Open `literal` rules.
    depth: usize,
    /// The cursor where the nesting cap was hit.
    too_deep: Option<usize>,
}

impl<'a> Parser<'a> {
    fn new(s: &'a str) -> Self {
        Parser { s, pos: 0, furthest: None, errors: Vec::new(), suggestions: Vec::new(), depth: 0, too_deep: None }
    }

    fn rest(&self) -> &'a str {
        &self.s[self.pos..]
    }

    /// `ErrorCollector.store`: an error past the furthest cursor replaces the earlier ones, one behind it is dropped.
    fn store(&mut self, at: usize, message: &str) {
        if self.furthest.is_some_and(|f| at < f) {
            return;
        }
        if self.furthest != Some(at) {
            self.furthest = Some(at);
            self.errors.clear();
            self.suggestions.clear();
        }
        self.errors.push(message.to_string());
    }

    /// The error `Grammar.parseForCommands` throws: the first message stored at the furthest cursor.
    fn error(&self) -> SnbtError {
        let at = self.furthest.unwrap_or(self.pos);
        let message = self.errors.first().map_or("Failed to parse", String::as_str);
        SnbtError::new(at, message)
    }

    /// `StringReaderTerms.characters`: skips whitespace, then reads one character of `set`. Otherwise it stores
    /// `Expected literal a|b` at the cursor and fails.
    fn chars(&mut self, set: &[char]) -> Option<char> {
        self.skip_ws();
        match self.rest().chars().next() {
            Some(c) if set.contains(&c) => {
                self.pos += c.len_utf8();
                Some(c)
            }
            _ => {
                let joined = set.iter().map(char::to_string).collect::<Vec<_>>().join("|");
                let at = self.pos;
                self.store(at, &format!("Expected literal {joined}"));
                if self.furthest == Some(at) {
                    for &c in set {
                        if !self.suggestions.contains(&c) {
                            self.suggestions.push(c);
                        }
                    }
                }
                None
            }
        }
    }

    fn ch(&mut self, c: char) -> bool {
        self.chars(&[c]).is_some()
    }

    /// `StringReader.skipWhitespace`.
    fn skip_ws(&mut self) {
        let rest = self.rest();
        self.pos += rest.len() - rest.trim_start_matches(is_java_whitespace).len();
    }

    /// A positive lookahead over one terminal: whether the next non-whitespace character satisfies `pred`. The
    /// cursor stays put and nothing is stored.
    fn ahead(&self, pred: impl Fn(char) -> bool) -> bool {
        self.rest().trim_start_matches(is_java_whitespace).chars().next().is_some_and(pred)
    }

    /// `NumberRunParseRule`: a run of `accepts` after whitespace, without a `_` at either end.
    fn number_run(&mut self, accepts: fn(char) -> bool, no_value: &str) -> Option<String> {
        self.skip_ws();
        let len = run_len(self.rest(), accepts);
        if len == 0 {
            self.store(self.pos, no_value);
            return None;
        }
        let run = self.rest()[..len].to_string();
        if run.starts_with('_') || run.ends_with('_') {
            self.store(self.pos, UNDERSCORE_NOT_ALLOWED);
            return None;
        }
        self.pos += len;
        Some(run)
    }

    /// `GreedyPredicateParseRule`: between `min` and `max` characters that `accepts`, with no whitespace skip.
    fn greedy(&mut self, min: usize, max: usize, accepts: fn(char) -> bool, error: &str) -> Option<String> {
        let mut len = 0;
        let mut count = 0;
        for c in self.rest().chars() {
            if count == max || !accepts(c) {
                break;
            }
            len += c.len_utf8();
            count += 1;
        }
        if count < min {
            self.store(self.pos, error);
            return None;
        }
        let out = self.rest()[..len].to_string();
        self.pos += len;
        Some(out)
    }
}

/// The byte length of the leading run of `rest` whose characters satisfy `accepts`.
fn run_len(rest: &str, accepts: impl Fn(char) -> bool) -> usize {
    rest.chars().take_while(|&c| accepts(c)).map(char::len_utf8).sum()
}

/// `Term.optional` / a sequence: a failed `f` leaves the cursor where it started.
fn attempt<T>(p: &mut Parser, f: impl FnOnce(&mut Parser) -> Option<T>) -> Option<T> {
    let m = p.pos;
    let r = f(p);
    if r.is_none() {
        p.pos = m;
    }
    r
}

fn is_decimal(c: char) -> bool {
    c.is_ascii_digit() || c == '_'
}

fn is_hex(c: char) -> bool {
    c.is_ascii_hexdigit() || c == '_'
}

fn is_binary(c: char) -> bool {
    matches!(c, '0' | '1' | '_')
}

fn is_hex_digit(c: char) -> bool {
    c.is_ascii_hexdigit()
}

/// `SnbtGrammar.canStartNumber`.
fn can_start_number(c: char) -> bool {
    matches!(c, '+' | '-' | '.' | '0'..='9')
}

/// Brigadier `StringReader.isAllowedInUnquotedString`.
fn is_unquoted(c: char) -> bool {
    matches!(c, '0'..='9' | 'a'..='z' | 'A'..='Z' | '_' | '-' | '.' | '+')
}

fn strip_underscores(s: &str) -> String {
    s.chars().filter(|&c| c != '_').collect()
}

// ---------------------------------------------------------------------------
// Numbers
// ---------------------------------------------------------------------------

/// `sign`: `+` or `-`.
fn sign(p: &mut Parser) -> Option<Sign> {
    let m = p.pos;
    if p.ch('+') {
        return Some(Sign::Plus);
    }
    p.pos = m;
    if p.ch('-') {
        return Some(Sign::Minus);
    }
    p.pos = m;
    None
}

const SIZE_SUFFIXES: [(char, char, IntType); 4] = [
    ('b', 'B', IntType::Byte),
    ('s', 'S', IntType::Short),
    ('i', 'I', IntType::Int),
    ('l', 'L', IntType::Long),
];

/// The `b|s|i|l` size letter of an integer suffix.
fn size_suffix(p: &mut Parser) -> Option<IntType> {
    let m = p.pos;
    for (lower, upper, ty) in SIZE_SUFFIXES {
        if p.chars(&[lower, upper]).is_some() {
            return Some(ty);
        }
        p.pos = m;
    }
    None
}

/// `integerSuffix`: `u` or `s` then a size letter, or a bare size letter.
fn integer_suffix(p: &mut Parser) -> Option<IntSuffix> {
    let m = p.pos;
    for (prefix, signed) in [(['u', 'U'], false), (['s', 'S'], true)] {
        if p.chars(&prefix).is_some() {
            if let Some(ty) = size_suffix(p) {
                return Some(IntSuffix { signed: Some(signed), ty: Some(ty) });
            }
        }
        p.pos = m;
    }
    for (lower, upper, ty) in SIZE_SUFFIXES {
        if p.chars(&[lower, upper]).is_some() {
            return Some(IntSuffix { signed: None, ty: Some(ty) });
        }
        p.pos = m;
    }
    None
}

/// `integerLiteral`'s numeral: `0` (with its cut), or a decimal run.
fn integer_numeral(p: &mut Parser) -> Option<(Base, String)> {
    let m = p.pos;
    if p.ch('0') {
        // The cut after `0`: a failure below does not try a plain decimal run.
        return zero_numeral(p);
    }
    p.pos = m;
    p.number_run(is_decimal, EXPECTED_DECIMAL).map(|d| (Base::Decimal, d))
}

/// The alternatives after `0`: `x` with a cut, `b`, a decimal run (a cut that fails with a leading-zero error), and `0`.
fn zero_numeral(p: &mut Parser) -> Option<(Base, String)> {
    let m = p.pos;
    if p.chars(&['x', 'X']).is_some() {
        return p.number_run(is_hex, EXPECTED_HEX).map(|d| (Base::Hex, d));
    }
    p.pos = m;
    if p.chars(&['b', 'B']).is_some() {
        if let Some(d) = p.number_run(is_binary, EXPECTED_BINARY) {
            return Some((Base::Binary, d));
        }
    }
    p.pos = m;
    if p.number_run(is_decimal, EXPECTED_DECIMAL).is_some() {
        p.store(p.pos, LEADING_ZERO);
        return None;
    }
    p.pos = m;
    Some((Base::Decimal, "0".to_string()))
}

/// `integerLiteral`: an optional sign, the numeral and an optional suffix.
fn integer_literal(p: &mut Parser) -> Option<IntLit> {
    attempt(p, |p| {
        let sgn = sign(p).unwrap_or(Sign::Plus);
        let (base, digits) = integer_numeral(p)?;
        let suffix = integer_suffix(p).unwrap_or(IntSuffix { signed: None, ty: None });
        Some(IntLit { sign: sgn, base, digits, suffix })
    })
}

/// `floatExponentPart`: `e`, an optional sign, a decimal run.
fn float_exponent(p: &mut Parser) -> Option<(Sign, String)> {
    attempt(p, |p| {
        p.chars(&['e', 'E']).map(drop)?;
        let exp_sign = sign(p).unwrap_or(Sign::Plus);
        let digits = p.number_run(is_decimal, EXPECTED_DECIMAL)?;
        Some((exp_sign, digits))
    })
}

/// `floatTypeSuffix`: `f` or `d`.
fn float_type_suffix(p: &mut Parser) -> Option<FloatSuffix> {
    let m = p.pos;
    if p.chars(&['f', 'F']).is_some() {
        return Some(FloatSuffix::Float);
    }
    p.pos = m;
    if p.chars(&['d', 'D']).is_some() {
        return Some(FloatSuffix::Double);
    }
    p.pos = m;
    None
}

/// The parts of a float literal: whole, fraction, exponent and suffix.
type FloatParts = (Option<String>, Option<String>, Option<(Sign, String)>, Option<FloatSuffix>);

/// The four alternatives of `floatLiteral`, after its optional sign.
fn float_body(p: &mut Parser) -> Option<FloatParts> {
    let m = p.pos;
    // A: `whole . fraction? exponent? suffix?`; the cut after `.` commits to it.
    let whole_dot = attempt(p, |p| {
        let whole = p.number_run(is_decimal, EXPECTED_DECIMAL)?;
        p.ch('.').then_some(whole)
    });
    if let Some(whole) = whole_dot {
        let fraction = attempt(p, |p| p.number_run(is_decimal, EXPECTED_DECIMAL));
        let exponent = attempt(p, float_exponent);
        let suffix = attempt(p, float_type_suffix);
        return Some((Some(whole), fraction, exponent, suffix));
    }
    // B: `. fraction exponent? suffix?`; the cut after `.` commits to it.
    if p.ch('.') {
        let Some(fraction) = p.number_run(is_decimal, EXPECTED_DECIMAL) else {
            p.pos = m;
            return None;
        };
        let exponent = attempt(p, float_exponent);
        let suffix = attempt(p, float_type_suffix);
        return Some((None, Some(fraction), exponent, suffix));
    }
    p.pos = m;
    // C: `whole exponent suffix?`; the cut after the exponent commits to it.
    let whole_exponent = attempt(p, |p| {
        let whole = p.number_run(is_decimal, EXPECTED_DECIMAL)?;
        let exponent = float_exponent(p)?;
        Some((whole, exponent))
    });
    if let Some((whole, exponent)) = whole_exponent {
        let suffix = attempt(p, float_type_suffix);
        return Some((Some(whole), None, Some(exponent), suffix));
    }
    // D: `whole exponent? suffix`.
    let whole_suffix = attempt(p, |p| {
        let whole = p.number_run(is_decimal, EXPECTED_DECIMAL)?;
        let exponent = attempt(p, float_exponent);
        let suffix = float_type_suffix(p)?;
        Some((whole, exponent, suffix))
    });
    whole_suffix.map(|(whole, exponent, suffix)| (Some(whole), None, exponent, Some(suffix)))
}

/// `createFloat`: the literal's text, parsed as a finite `f32` or `f64`.
fn create_float(p: &mut Parser, sgn: Sign, parts: FloatParts) -> Option<Tag> {
    let (whole, fraction, exponent, suffix) = parts;
    let mut text = String::new();
    if sgn == Sign::Minus {
        text.push('-');
    }
    if let Some(w) = whole {
        text.push_str(&strip_underscores(&w));
    }
    if let Some(f) = fraction {
        text.push('.');
        text.push_str(&strip_underscores(&f));
    }
    if let Some((exp_sign, digits)) = exponent {
        text.push('e');
        if exp_sign == Sign::Minus {
            text.push('-');
        }
        text.push_str(&strip_underscores(&digits));
    }
    match suffix {
        Some(FloatSuffix::Float) => match text.parse::<f32>() {
            Ok(v) if v.is_finite() => Some(Tag::Float(v)),
            _ => {
                p.store(p.pos, NON_FINITE);
                None
            }
        },
        None | Some(FloatSuffix::Double) => match text.parse::<f64>() {
            Ok(v) if v.is_finite() => Some(Tag::Double(v)),
            _ => {
                p.store(p.pos, NON_FINITE);
                None
            }
        },
    }
}

/// `floatLiteral`: an optional sign, the alternatives, and the value built by `createFloat`.
fn float_literal(p: &mut Parser) -> Option<Tag> {
    attempt(p, |p| {
        let sgn = sign(p).unwrap_or(Sign::Plus);
        let parts = float_body(p)?;
        create_float(p, sgn, parts)
    })
}

/// `IntegerLiteral.create`: the literal as `ty`, parsed the way Java parses it.
fn int_value(p: &mut Parser, lit: &IntLit, ty: IntType) -> Option<Tag> {
    let signed = lit.suffix.signed.unwrap_or(lit.base == Base::Decimal);
    if !signed && lit.sign == Sign::Minus {
        p.store(p.pos, NON_NEGATIVE);
        return None;
    }
    let digits = strip_underscores(&lit.digits);
    let text = if lit.sign == Sign::Minus { format!("-{digits}") } else { digits };
    let radix = match lit.base {
        Base::Binary => 2,
        Base::Decimal => 10,
        Base::Hex => 16,
    };
    let parsed = if signed { parse_signed(&text, radix, ty) } else { parse_unsigned(&text, radix, ty) };
    match parsed {
        Ok(tag) => Some(tag),
        Err(detail) => {
            p.store(p.pos, &format!("Failed to parse number: {detail}"));
            None
        }
    }
}

/// The sign and magnitude of a literal's digits; `None` past `u128`.
fn magnitude(text: &str, radix: u32) -> (bool, Option<u128>) {
    let (neg, digits) = match text.strip_prefix('-') {
        Some(d) => (true, d),
        None => (false, text),
    };
    let mag = digits.chars().try_fold(0u128, |acc, c| {
        acc.checked_mul(u128::from(radix))?.checked_add(u128::from(c.to_digit(radix)?))
    });
    (neg, mag)
}

/// Whether a value fits the signed `bits`-bit range (Java's `parseInt`/`parseLong` overflow check).
fn fits_signed(neg: bool, mag: Option<u128>, bits: u32) -> bool {
    let Some(m) = mag else { return false };
    let limit = 1u128 << (bits - 1);
    if neg {
        m <= limit
    } else {
        m < limit
    }
}

/// The message of `NumberFormatException.forInputString`.
fn for_input(text: &str, radix: u32) -> String {
    let radix_note = if radix == 10 { String::new() } else { format!(" under radix {radix}") };
    format!("For input string: \"{text}\"{radix_note}")
}

/// `Byte.parseByte`, `Short.parseShort`, `Integer.parseInt`, `Long.parseLong` (the signed branch of `create`).
fn parse_signed(text: &str, radix: u32, ty: IntType) -> Result<Tag, String> {
    let (neg, mag) = magnitude(text, radix);
    let value = || {
        let m = mag.unwrap_or(0) as i128;
        if neg {
            -m
        } else {
            m
        }
    };
    match ty {
        IntType::Long if fits_signed(neg, mag, 64) => Ok(Tag::Long(value() as i64)),
        IntType::Int if fits_signed(neg, mag, 32) => Ok(Tag::Int(value() as i32)),
        IntType::Long | IntType::Int => Err(for_input(text, radix)),
        IntType::Short | IntType::Byte => {
            if !fits_signed(neg, mag, 32) {
                return Err(for_input(text, radix));
            }
            if ty == IntType::Short {
                if !fits_signed(neg, mag, 16) {
                    return Err(format!("Value out of range. Value:\"{text}\" Radix:{radix}"));
                }
                Ok(Tag::Short(value() as i16))
            } else {
                if !fits_signed(neg, mag, 8) {
                    return Err(format!("Value out of range. Value:\"{text}\" Radix:{radix}"));
                }
                Ok(Tag::Byte(value() as i8))
            }
        }
    }
}

/// The unsigned branch of `create`: `UnsignedBytes.parseUnsignedByte`, the grammar's `parseUnsignedShort`,
/// `Integer.parseUnsignedInt` and `Long.parseUnsignedLong`.
fn parse_unsigned(text: &str, radix: u32, ty: IntType) -> Result<Tag, String> {
    let (_, mag) = magnitude(text, radix);
    match ty {
        IntType::Byte | IntType::Short => {
            if !fits_signed(false, mag, 32) {
                return Err(for_input(text, radix));
            }
            let v = mag.unwrap_or(0);
            if ty == IntType::Short {
                if v > 0xFFFF {
                    return Err(format!("out of range: {v}"));
                }
                Ok(Tag::Short(v as u16 as i16))
            } else {
                if v > 0xFF {
                    return Err(format!("out of range: {v}"));
                }
                Ok(Tag::Byte(v as u8 as i8))
            }
        }
        IntType::Int => match mag {
            Some(m) if m <= u128::from(u32::MAX) => Ok(Tag::Int(m as u32 as i32)),
            _ if fits_signed(false, mag, 64) => Err(format!("String value {text} exceeds range of unsigned int.")),
            _ => Err(for_input(text, radix)),
        },
        IntType::Long => match mag {
            Some(m) if m <= u128::from(u64::MAX) => Ok(Tag::Long(m as u64 as i64)),
            _ => Err(format!("String value {text} exceeds range of unsigned long.")),
        },
    }
}

// ---------------------------------------------------------------------------
// Strings
// ---------------------------------------------------------------------------

fn is_plain(c: char) -> bool {
    !matches!(c, '"' | '\'' | '\\')
}

fn is_name_char(c: char) -> bool {
    c == '-' || c == ' ' || c.is_ascii_alphanumeric()
}

/// The code point of a hex escape: at most U+10FFFF, not a surrogate (see the module notes).
fn code_point(p: &mut Parser, digits: &str) -> Option<String> {
    let cp = u32::from_str_radix(digits, 16).unwrap_or(u32::MAX);
    if cp > 0x10FFFF {
        p.store(p.pos, &format!("Invalid Unicode character value: U+{cp:08X}"));
        return None;
    }
    match char::from_u32(cp) {
        Some(c) => Some(c.to_string()),
        None => {
            p.store(p.pos, &format!("invalid code point U+{cp:08X} (surrogates unsupported)"));
            None
        }
    }
}

/// `string_escape_sequence`: a plain escape, `\xHH`, `\uHHHH`, `\UHHHHHHHH`, or `\N{name}`.
fn escape_sequence(p: &mut Parser) -> Option<String> {
    const PLAIN: [(char, &str); 9] = [
        ('b', "\u{8}"),
        ('s', " "),
        ('t', "\t"),
        ('n', "\n"),
        ('f', "\u{c}"),
        ('r', "\r"),
        ('\\', "\\"),
        ('\'', "'"),
        ('"', "\""),
    ];
    let m = p.pos;
    for (c, value) in PLAIN {
        if p.ch(c) {
            return Some(value.to_string());
        }
        p.pos = m;
    }
    for (c, size) in [('x', 2usize), ('u', 4), ('U', 8)] {
        let digits = attempt(p, |p| {
            if !p.ch(c) {
                return None;
            }
            p.greedy(size, size, is_hex_digit, &format!("Expected a character literal of length {size}"))
        });
        if let Some(digits) = digits {
            return code_point(p, &digits);
        }
        p.pos = m;
    }
    let named = attempt(p, |p| {
        p.ch('N').then_some(())?;
        p.ch('{').then_some(())?;
        p.greedy(1, usize::MAX, is_name_char, INVALID_NAME)?;
        p.ch('}').then_some(())
    });
    if named.is_some() {
        // `Character.codePointOf` needs the Unicode name table, which this crate does not carry.
        p.store(p.pos, INVALID_NAME);
    }
    p.pos = m;
    None
}

/// One chunk of a quoted string: plain text, an escape, or the other quote character, which the grammar admits.
fn string_chunk(p: &mut Parser, other: char) -> Option<String> {
    let m = p.pos;
    if let Some(s) = p.greedy(1, usize::MAX, is_plain, INVALID_STRING) {
        return Some(s);
    }
    p.pos = m;
    if let Some(s) = attempt(p, |p| {
        p.ch('\\').then_some(())?;
        escape_sequence(p)
    }) {
        return Some(s);
    }
    p.pos = m;
    if p.ch(other) {
        return Some(other.to_string());
    }
    p.pos = m;
    None
}

/// The chunks of a quoted string's body, joined. `other` is the quote character that is not the delimiter.
fn string_contents(p: &mut Parser, other: char) -> String {
    let mut out = String::new();
    loop {
        let m = p.pos;
        match string_chunk(p, other) {
            Some(s) => out.push_str(&s),
            None => {
                p.pos = m;
                break;
            }
        }
    }
    out
}

/// `quotedStringLiteral`: `"…"` (a cut once the opening quote is read) or `'…'`.
fn quoted_string_literal(p: &mut Parser) -> Option<String> {
    let m = p.pos;
    if p.ch('"') {
        let contents = string_contents(p, '\'');
        if p.ch('"') {
            return Some(contents);
        }
        p.pos = m;
        return None;
    }
    p.pos = m;
    if p.ch('\'') {
        let contents = string_contents(p, '"');
        if p.ch('\'') {
            return Some(contents);
        }
    }
    p.pos = m;
    None
}

/// `unquotedString`: `readUnquotedString` after whitespace, at least one character.
fn unquoted_string(p: &mut Parser) -> Option<String> {
    p.skip_ws();
    let len = run_len(p.rest(), is_unquoted);
    if len == 0 {
        p.store(p.pos, EXPECTED_UNQUOTED);
        return None;
    }
    let word = p.rest()[..len].to_string();
    p.pos += len;
    Some(word)
}

// ---------------------------------------------------------------------------
// Containers and the top rule
// ---------------------------------------------------------------------------

/// `Term.repeatedWithTrailingSeparator` with no minimum: `element (sep element)* sep?`.
fn separated<T>(p: &mut Parser, sep: char, element: fn(&mut Parser) -> Option<T>) -> Vec<T> {
    let mut items = Vec::new();
    loop {
        let before = p.pos;
        if !items.is_empty() && !p.ch(sep) {
            p.pos = before;
            break;
        }
        let after = p.pos;
        match element(p) {
            Some(v) => items.push(v),
            None => {
                p.pos = after;
                break;
            }
        }
    }
    items
}

/// `builtin`: `SnbtOperations.BUILTIN_OPERATIONS`, `bool(x)` and `uuid(x)`. Any other name and arity is
/// `No such operation`.
fn builtin(p: &mut Parser, name: &str, args: &[Tag]) -> Option<Tag> {
    match (name, args) {
        ("bool", [arg]) => match arg.as_f64() {
            // `NbtOps` reads a boolean or a number; a number is true when it is not zero.
            Some(n) => Some(Tag::Byte(i8::from(n != 0.0))),
            None => {
                p.store(p.pos, EXPECTED_NUMBER_OR_BOOLEAN);
                None
            }
        },
        ("uuid", [Tag::String(s)]) => match uuid::Uuid::parse_str(s) {
            // `UUIDUtil.uuidToIntArray`: the most significant word's halves, then the least significant's.
            Ok(u) => {
                let (msb, lsb) = u.as_u64_pair();
                Some(Tag::IntArray(vec![(msb >> 32) as i32, msb as i32, (lsb >> 32) as i32, lsb as i32]))
            }
            Err(_) => {
                p.store(p.pos, EXPECTED_STRING_UUID);
                None
            }
        },
        ("uuid", [_]) => {
            p.store(p.pos, EXPECTED_STRING_UUID);
            None
        }
        _ => {
            p.store(p.pos, &format!("No such operation: {name}/{}", args.len()));
            None
        }
    }
}

/// `unquotedStringOrBuiltIn`: a word, optionally followed by `(arguments)`. The action runs after the whole rule,
/// so its errors sit at the cursor after the arguments.
fn unquoted_or_builtin(p: &mut Parser) -> Option<Tag> {
    let contents = unquoted_string(p)?;
    let args = attempt(p, |p| {
        p.ch('(').then_some(())?;
        let list = separated(p, ',', literal);
        p.ch(')').then_some(list)
    });
    let first = contents.chars().next()?;
    if can_start_number(first) {
        p.store(p.pos, INVALID_UNQUOTED_START);
        return None;
    }
    match args {
        Some(args) => builtin(p, &contents, &args),
        None if contents.eq_ignore_ascii_case("true") => Some(Tag::Byte(1)),
        None if contents.eq_ignore_ascii_case("false") => Some(Tag::Byte(0)),
        None => Some(Tag::String(contents)),
    }
}

/// `mapKey`: a quoted or an unquoted string.
fn map_key(p: &mut Parser) -> Option<String> {
    attempt(p, quoted_string_literal).or_else(|| attempt(p, unquoted_string))
}

/// `mapEntry`: `key : literal`. An empty key is an error at the end of the entry.
fn map_entry(p: &mut Parser) -> Option<(String, Tag)> {
    attempt(p, |p| {
        let key = map_key(p)?;
        p.ch(':').then_some(())?;
        let value = literal(p)?;
        if key.is_empty() {
            p.store(p.pos, EMPTY_KEY);
            return None;
        }
        Some((key, value))
    })
}

/// `mapLiteral`: `{ entries }`. A later duplicate key replaces the value.
fn map_literal(p: &mut Parser) -> Option<Tag> {
    if !p.ch('{') {
        return None;
    }
    let entries = separated(p, ',', map_entry);
    if !p.ch('}') {
        return None;
    }
    let mut map = Compound::new();
    for (key, value) in entries {
        map.insert(key, value);
    }
    Some(Tag::Compound(map))
}

/// `arrayPrefix`: an uppercase `B`, `L` or `I`.
fn array_prefix(p: &mut Parser) -> Option<ArrayKind> {
    let m = p.pos;
    for (c, kind) in [('B', ArrayKind::Byte), ('L', ArrayKind::Long), ('I', ArrayKind::Int)] {
        if p.ch(c) {
            return Some(kind);
        }
        p.pos = m;
    }
    None
}

/// `ArrayPrefix.create`: each entry is parsed as the element type (its own suffix when allowed, else the array's
/// default), then stored in the array.
fn array_value(p: &mut Parser, kind: ArrayKind, entries: &[IntLit]) -> Option<Tag> {
    let mut values = Vec::with_capacity(entries.len());
    for lit in entries {
        let ty = match lit.suffix.ty {
            None => kind.default_type(),
            Some(ty) if kind.allows(ty) => ty,
            Some(_) => {
                p.store(p.pos, INVALID_ARRAY_ELEMENT);
                return None;
            }
        };
        values.push(int_value(p, lit, ty)?);
    }
    let as_i64 = |t: &Tag| match t {
        Tag::Byte(v) => i64::from(*v),
        Tag::Short(v) => i64::from(*v),
        Tag::Int(v) => i64::from(*v),
        Tag::Long(v) => *v,
        _ => 0,
    };
    Some(match kind {
        ArrayKind::Byte => Tag::ByteArray(values.iter().map(|t| as_i64(t) as i8).collect()),
        ArrayKind::Int => Tag::IntArray(values.iter().map(|t| as_i64(t) as i32).collect()),
        ArrayKind::Long => Tag::LongArray(values.iter().map(as_i64).collect()),
    })
}

/// `listLiteral`: `[ entries ]`, or a typed array `[B;…]`, `[I;…]`, `[L;…]` whose prefix is tried first.
fn list_literal(p: &mut Parser) -> Option<Tag> {
    if !p.ch('[') {
        return None;
    }
    let array = attempt(p, |p| {
        let kind = array_prefix(p)?;
        p.ch(';').then_some(())?;
        Some((kind, separated(p, ',', integer_literal)))
    });
    let items = if array.is_none() { separated(p, ',', literal) } else { Vec::new() };
    if !p.ch(']') {
        return None;
    }
    match array {
        Some((kind, entries)) if entries.is_empty() => Some(match kind {
            ArrayKind::Byte => Tag::ByteArray(Vec::new()),
            ArrayKind::Int => Tag::IntArray(Vec::new()),
            ArrayKind::Long => Tag::LongArray(Vec::new()),
        }),
        Some((kind, entries)) => array_value(p, kind, &entries),
        None => Some(Tag::List(List(items))),
    }
}

/// `literal`: the value at the cursor. Opening a literal past `MAX_DEPTH` nested ones fails the parse (a server stack
/// cannot take deeper recursion).
fn literal(p: &mut Parser) -> Option<Tag> {
    if p.depth >= MAX_DEPTH {
        p.too_deep.get_or_insert(p.pos);
        return None;
    }
    p.depth += 1;
    let r = attempt(p, literal_alternatives);
    p.depth -= 1;
    r
}

fn literal_alternatives(p: &mut Parser) -> Option<Tag> {
    let m = p.pos;
    // A number: a float, or else an integer whose value the action builds after the rule.
    if p.ahead(can_start_number) {
        if let Some(tag) = attempt(p, float_literal) {
            return Some(tag);
        }
        if let Some(lit) = attempt(p, integer_literal) {
            return int_value(p, &lit, lit.suffix.ty.unwrap_or(IntType::Int));
        }
    }
    p.pos = m;
    // The next four alternatives begin with a lookahead; the cut after it commits to that alternative.
    if p.ahead(|c| c == '"' || c == '\'') {
        return quoted_string_literal(p).map(Tag::String);
    }
    if p.ahead(|c| c == '{') {
        return map_literal(p);
    }
    if p.ahead(|c| c == '[') {
        return list_literal(p);
    }
    unquoted_or_builtin(p)
}

/// `TagParser.parseAsArgument`: the SNBT value at the start of `input` and the bytes it spans.
pub(super) fn parse_prefix(input: &str) -> Result<(Tag, usize), SnbtError> {
    let mut p = Parser::new(input);
    let tag = literal(&mut p);
    if let Some(at) = p.too_deep {
        return Err(SnbtError::new(at, "Tag nesting is too deep"));
    }
    match tag {
        Some(tag) => Ok((tag, p.pos)),
        None => Err(p.error()),
    }
}

/// `Grammar.parseForSuggestions` for an SNBT value at the start of `input`: the cursor of the furthest error the grammar
/// stored (the parse may succeed) and the characters its terminals expected there. `None` when nothing was expected.
pub(super) fn expected_chars(input: &str) -> Option<(usize, Vec<char>)> {
    let mut p = Parser::new(input);
    let _ = literal(&mut p);
    let at = p.furthest?;
    (!p.suggestions.is_empty()).then_some((at, p.suggestions))
}

/// The part of `input` after its leading whitespace (`StringReader.skipWhitespace`).
pub(super) fn skip_whitespace(input: &str) -> &str {
    input.trim_start_matches(is_java_whitespace)
}
