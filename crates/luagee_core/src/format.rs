//! Pure string-formatting and `%q`-quoting kernels shared between `luagee` and `luagee_aot_rt`.

use crate::{number, shown};

/// One `%` item's flags, width and precision.
#[derive(Clone, Copy, Default)]
pub struct Spec {
    pub left: bool,
    plus: bool,
    space: bool,
    alternate: bool,
    pub zero: bool,
    pub width: usize,
    pub precision: Option<usize>,
}

enum RenderedBody {
    /// Digits written right-aligned into `buf[start..32]`.
    Inline([u8; 32], u8),
    Heap(String),
}

/// A number's text before padding: a sign or radix prefix (zeros go after it) and the digits.
pub struct Rendered {
    prefix: [u8; 3],
    prefix_len: u8,
    body: RenderedBody,
    /// Whether the `0` flag pads with zeros.
    pub numeric: bool,
}

impl Rendered {
    #[inline]
    fn from_inline(prefix: &[u8], buf: [u8; 32], start: u8, numeric: bool) -> Self {
        let mut stored = [0u8; 3];
        stored[..prefix.len()].copy_from_slice(prefix);
        Self {
            prefix: stored,
            prefix_len: prefix.len() as u8,
            body: RenderedBody::Inline(buf, start),
            numeric,
        }
    }

    #[inline]
    fn from_string(prefix: &[u8], body: String, numeric: bool) -> Self {
        let mut stored = [0u8; 3];
        stored[..prefix.len()].copy_from_slice(prefix);
        Self {
            prefix: stored,
            prefix_len: prefix.len() as u8,
            body: RenderedBody::Heap(body),
            numeric,
        }
    }

    #[inline(always)]
    #[must_use]
    pub fn prefix(&self) -> &[u8] {
        &self.prefix[..usize::from(self.prefix_len)]
    }

    #[inline(always)]
    #[must_use]
    pub fn body(&self) -> &[u8] {
        match &self.body {
            RenderedBody::Inline(buf, start) => &buf[usize::from(*start)..],
            RenderedBody::Heap(s) => s.as_bytes(),
        }
    }
}

#[inline]
fn parse_spec(mut text: &[u8]) -> (Spec, &[u8]) {
    let mut spec = Spec::default();
    while let Some((&flag, tail)) = text.split_first() {
        match flag {
            b'-' => spec.left = true,
            b'+' => spec.plus = true,
            b' ' => spec.space = true,
            b'#' => spec.alternate = true,
            b'0' => spec.zero = true,
            _ => break,
        }
        text = tail;
    }
    (spec.width, text) = format_digits(text);
    if let Some(tail) = text.strip_prefix(b".") {
        let (precision, tail) = format_digits(tail);
        spec.precision = Some(precision);
        text = tail;
    }
    (spec, text)
}

#[inline]
fn format_digits(mut text: &[u8]) -> (usize, &[u8]) {
    let mut number = 0;
    for _ in 0..2 {
        let Some((&digit @ b'0'..=b'9', tail)) = text.split_first() else {
            break;
        };
        number = 10 * number + usize::from(digit - b'0');
        text = tail;
    }
    (number, text)
}

/// The text of a number under one of the conversions `diuoxXaAeEfFgG`.
#[inline]
#[must_use]
pub fn render_number(n: f64, conversion: u8, spec: &Spec) -> Rendered {
    match conversion {
        b'd' | b'i' => format_integer(number::to_int64(n), spec),
        b'u' | b'o' | b'x' | b'X' => format_unsigned(number::to_uint64(n), conversion, spec),
        b'a' | b'A' => format_hex_float(n, conversion == b'A', spec),
        _ => format_float(n, conversion, spec),
    }
}

#[inline]
fn sign_of(negative: bool, spec: &Spec) -> &'static [u8] {
    if negative {
        b"-"
    } else if spec.plus {
        b"+"
    } else if spec.space {
        b" "
    } else {
        b""
    }
}

/// Formats `val` in base `radix` (8, 10, or 16) with optional precision into a 32-byte stack buffer (zero allocation
/// when `precision <= 32`).
#[inline]
fn format_radix_body(
    mut val: u64,
    radix: u64,
    upper: bool,
    precision: Option<usize>,
) -> RenderedBody {
    const LOWER: &[u8; 16] = b"0123456789abcdef";
    const UPPER: &[u8; 16] = b"0123456789ABCDEF";
    let table = if upper { UPPER } else { LOWER };
    let mut buf = [0u8; 32];
    let mut pos = 32usize;
    if val == 0 {
        if precision != Some(0) {
            pos -= 1;
            buf[pos] = b'0';
        }
    } else {
        while val > 0 {
            pos -= 1;
            buf[pos] = table[(val % radix) as usize];
            val /= radix;
        }
    }
    let min_digits = precision.unwrap_or(0);
    let len = 32 - pos;
    if min_digits > 32 {
        let mut s = String::with_capacity(min_digits);
        for _ in 0..(min_digits - len) {
            s.push('0');
        }
        s.push_str(std::str::from_utf8(&buf[pos..]).expect("ascii digits"));
        return RenderedBody::Heap(s);
    }
    while 32 - pos < min_digits {
        pos -= 1;
        buf[pos] = b'0';
    }
    RenderedBody::Inline(buf, pos as u8)
}

#[inline]
fn format_integer(n: i64, spec: &Spec) -> Rendered {
    let body = format_radix_body(n.unsigned_abs(), 10, false, spec.precision);
    let sign = sign_of(n < 0, spec);
    match body {
        RenderedBody::Inline(buf, start) => {
            Rendered::from_inline(sign, buf, start, spec.precision.is_none())
        }
        RenderedBody::Heap(s) => Rendered::from_string(sign, s, spec.precision.is_none()),
    }
}

#[inline]
fn format_unsigned(n: u64, conversion: u8, spec: &Spec) -> Rendered {
    let (radix, upper) = match conversion {
        b'u' => (10, false),
        b'o' => (8, false),
        b'x' => (16, false),
        _ => (16, true),
    };
    let body = format_radix_body(n, radix, upper, spec.precision);
    let starts_zero = match &body {
        RenderedBody::Inline(buf, start) => buf.get(usize::from(*start)) == Some(&b'0'),
        RenderedBody::Heap(s) => s.starts_with('0'),
    };
    let prefix: &[u8] = match conversion {
        b'o' if spec.alternate && !starts_zero => b"0",
        b'x' if spec.alternate && n != 0 => b"0x",
        b'X' if spec.alternate && n != 0 => b"0X",
        _ => b"",
    };
    match body {
        RenderedBody::Inline(buf, start) => {
            Rendered::from_inline(prefix, buf, start, spec.precision.is_none())
        }
        RenderedBody::Heap(s) => Rendered::from_string(prefix, s, spec.precision.is_none()),
    }
}

/// C's `%e`, `%f` and `%g` on a double: Rust's correctly rounded digits, laid out as C does.
fn format_float(n: f64, conversion: u8, spec: &Spec) -> Rendered {
    let upper = conversion.is_ascii_uppercase();
    let sign = if n.is_nan() {
        if spec.space { &b" "[..] } else { b"" }
    } else {
        sign_of(n.is_sign_negative(), spec)
    };
    if !n.is_finite() {
        let text = match (n.is_nan(), upper) {
            (true, true) => "NAN",
            (true, false) => "nan",
            (false, true) => "INF",
            (false, false) => "inf",
        };
        return Rendered::from_string(sign, text.to_owned(), false);
    }
    let precision = spec.precision.unwrap_or(6);
    let mut body = number::format_float_body(
        n.abs(),
        conversion.to_ascii_lowercase(),
        precision,
        spec.alternate,
    );
    if upper {
        body.make_ascii_uppercase();
    }
    Rendered::from_string(sign, body, true)
}

/// `%a`, as LuaJIT writes it, from the bits alone: a subnormal normalized to a leading 1, the 13 hex digits of the
/// mantissa without trailing zeros (or rounded half up to the precision, a carry making the leading digit 2), and the
/// binary exponent in decimal.
fn format_hex_float(n: f64, upper: bool, spec: &Spec) -> Rendered {
    const FRACTION: u64 = (1 << 52) - 1;
    if !n.is_finite() {
        return format_float(n, if upper { b'E' } else { b'e' }, spec);
    }
    let bits = n.to_bits();
    let sign = sign_of(bits >> 63 == 1, spec);
    let biased = ((bits >> 52) & 0x7ff) as i32;
    let fraction = bits & FRACTION;
    let (mut lead, mantissa, exponent) = match (biased, fraction) {
        (0, 0) => (0, 0, 0),
        (0, _) => {
            let top = 63 - fraction.leading_zeros() as i32;
            (1, (fraction << (52 - top)) & FRACTION, top - 1074)
        }
        _ => (1, fraction, biased - 1023),
    };
    let digits = match spec.precision {
        None => format!("{mantissa:013x}").trim_end_matches('0').to_owned(),
        Some(precision) if precision >= 13 => {
            format!("{mantissa:013x}{}", "0".repeat(precision - 13))
        }
        Some(precision) => {
            let shift = 4 * (13 - precision as u32);
            let mut rounded = (mantissa + (1 << (shift - 1))) >> shift;
            if rounded >> (4 * precision) != 0 {
                lead += 1;
                rounded &= (1 << (4 * precision)) - 1;
            }
            match precision {
                0 => String::new(),
                _ => format!("{rounded:0precision$x}"),
            }
        }
    };
    let point = if digits.is_empty() && !spec.alternate {
        ""
    } else {
        "."
    };
    let exponent_sign = if exponent < 0 { '-' } else { '+' };
    let mut body = format!(
        "{lead}{point}{digits}p{exponent_sign}{}",
        exponent.unsigned_abs()
    );
    let mut prefix = [0u8; 3];
    let n_sign = sign.len();
    prefix[..n_sign].copy_from_slice(sign);
    prefix[n_sign..n_sign + 2].copy_from_slice(if upper { b"0X" } else { b"0x" });
    if upper {
        body.make_ascii_uppercase();
    }
    Rendered::from_string(&prefix[..n_sign + 2], body, true)
}

/// One `%` directive following a literal prefix in a `string.format` template.
#[derive(Clone, Copy)]
pub enum FormatDirective {
    Percent,
    Item { spec: Spec, conversion: u8 },
}

/// Splits `rest` into `(literal_prefix, Option<FormatDirective>)`, advancing `rest` past both.
/// Returns `Err(invalid_option_bytes)` on a malformed `%` option (format with [`format_invalid_option`]).
#[inline]
pub fn next_format_piece<'a>(
    rest: &mut &'a [u8],
) -> Result<(&'a [u8], Option<FormatDirective>), &'a [u8]> {
    let slice = *rest;
    let Some(at) = slice.iter().position(|&c| c == b'%') else {
        *rest = b"";
        return Ok((slice, None));
    };
    let literal = &slice[..at];
    let item = &slice[at..];
    if item.get(1) == Some(&b'%') {
        *rest = &item[2..];
        return Ok((literal, Some(FormatDirective::Percent)));
    }
    let (spec, tail) = parse_spec(&item[1..]);
    let Some((&conversion, after)) = tail.split_first() else {
        return Err(item);
    };
    if !b"diuoxXceEfFgGaAqsp".contains(&conversion) {
        let bad = &item[..item.len() - after.len()];
        return Err(bad);
    }
    *rest = after;
    Ok((literal, Some(FormatDirective::Item { spec, conversion })))
}

/// Formats the Lua error message for an invalid `string.format` option returned by [`next_format_piece`].
#[cold]
#[inline(never)]
#[must_use]
pub fn format_invalid_option(bad: &[u8]) -> String {
    format!("invalid option '{}' to 'format'", shown(bad))
}

/// Padding counts around `(prefix, body)` for a `string.format` specifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PadPlan {
    pub left_spaces: usize,
    pub zeros: usize,
    pub right_spaces: usize,
}

impl PadPlan {
    #[inline]
    #[must_use]
    pub fn compute(spec: &Spec, prefix_len: usize, body_len: usize, numeric: bool) -> Self {
        let fill = spec.width.saturating_sub(prefix_len + body_len);
        if spec.left {
            Self {
                left_spaces: 0,
                zeros: 0,
                right_spaces: fill,
            }
        } else if spec.zero && numeric {
            Self {
                left_spaces: 0,
                zeros: fill,
                right_spaces: 0,
            }
        } else {
            Self {
                left_spaces: fill,
                zeros: 0,
                right_spaces: 0,
            }
        }
    }

    #[inline]
    #[must_use]
    pub const fn fill(self) -> usize {
        self.left_spaces + self.zeros + self.right_spaces
    }
}

/// Byte produced by `%c` in `string.format`.
#[inline]
#[must_use]
pub fn format_char_byte(n: f64) -> u8 {
    number::to_int32_indefinite(n) as u8
}

/// Total output length of `%q` including the surrounding quotes.
#[inline]
#[must_use]
pub fn quoted_len(bytes: &[u8]) -> usize {
    let inner: usize = bytes
        .iter()
        .enumerate()
        .map(|(i, &byte)| quoted_byte(byte, bytes.get(i + 1)).1)
        .fold(0, usize::saturating_add);
    inner.saturating_add(2)
}

/// `%q`'s escape of one byte and its length, which depends on whether a digit follows.
#[inline]
#[must_use]
pub fn quoted_byte(byte: u8, next: Option<&u8>) -> ([u8; 4], usize) {
    match byte {
        b'"' | b'\\' | b'\n' => ([b'\\', byte, 0, 0], 2),
        0 if !next.is_some_and(u8::is_ascii_digit) => ([b'\\', b'0', 0, 0], 2),
        mut c if c < 0x20 || c == 0x7f => {
            let digits = if next.is_some_and(u8::is_ascii_digit) || c >= 100 {
                3
            } else if c >= 10 {
                2
            } else {
                1
            };
            let mut escaped = [b'\\', 0, 0, 0];
            for index in (1..=digits).rev() {
                escaped[index] = b'0' + c % 10;
                c /= 10;
            }
            (escaped, digits + 1)
        }
        c => ([c, 0, 0, 0], 1),
    }
}
