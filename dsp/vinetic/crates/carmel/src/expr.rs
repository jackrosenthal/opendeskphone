//! Integer expressions for operands and directives.
//!
//! The grammar, from the loosest binding to the tightest: `|`, `^`, `&`,
//! `<<` and `>>`, `+` and `-`, `*`, `/`, and `%`, then the unary `+`, `-`,
//! and `~`.  Division truncates.  A number is decimal
//! or has a `0x`, `0o`, or `0b` prefix.  A symbol starts with a letter, `_`,
//! `@`, `$`, or `.`.

use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq, Clone)]
pub enum ExprError {
    #[error("unexpected '{0}'")]
    Unexpected(String),
    #[error("unexpected end of expression")]
    End,
    #[error("unknown symbol '{0}'")]
    Unknown(String),
    #[error("'{0}' is a reserved name")]
    Reserved(String),
    #[error("division by zero")]
    DivisionByZero,
    #[error("value out of range")]
    Overflow,
}

/// Parse a number with an optional sign: decimal, or with a `0x`, `0o`, or
/// `0b` prefix.
pub fn parse_int(text: &str) -> Option<i64> {
    let text = text.trim();
    let (negative, digits) = match text.as_bytes().first()? {
        b'-' => (true, &text[1..]),
        b'+' => (false, &text[1..]),
        _ => (false, text),
    };
    let value = parse_unsigned(digits)?;
    Some(if negative { -value } else { value })
}

fn parse_unsigned(digits: &str) -> Option<i64> {
    if digits.is_empty() || !digits.bytes().all(|c| c.is_ascii_alphanumeric()) {
        return None;
    }
    let prefix = digits.get(..2).map(str::to_ascii_lowercase);
    match prefix.as_deref() {
        Some("0x") => i64::from_str_radix(&digits[2..], 16).ok(),
        Some("0o") => i64::from_str_radix(&digits[2..], 8).ok(),
        Some("0b") => i64::from_str_radix(&digits[2..], 2).ok(),
        // A leading zero would read as octal in C; refuse the ambiguity.
        _ if digits.len() > 1 && digits.starts_with('0') && digits.bytes().any(|c| c != b'0') => {
            None
        }
        _ => digits.parse().ok(),
    }
}

fn is_symbol_start(c: u8) -> bool {
    c.is_ascii_alphabetic() || matches!(c, b'_' | b'@' | b'$' | b'.')
}

fn is_symbol_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'_' | b'@' | b'$' | b'.')
}

struct Parser<'a, 'b> {
    text: &'a str,
    pos: usize,
    symbol: &'b mut dyn FnMut(&str) -> Result<i64, ExprError>,
}

type Binary = fn(i64, i64) -> Result<i64, ExprError>;

const LEVELS: &[&[(&str, Binary)]] = &[
    &[("|", |a, b| Ok(a | b))],
    &[("^", |a, b| Ok(a ^ b))],
    &[("&", |a, b| Ok(a & b))],
    &[("<<", shl), (">>", shr)],
    &[
        ("+", |a, b| a.checked_add(b).ok_or(ExprError::Overflow)),
        ("-", |a, b| a.checked_sub(b).ok_or(ExprError::Overflow)),
    ],
    &[
        ("*", |a, b| a.checked_mul(b).ok_or(ExprError::Overflow)),
        ("/", div),
        ("%", rem),
    ],
];

fn shl(a: i64, b: i64) -> Result<i64, ExprError> {
    let n = u32::try_from(b).map_err(|_| ExprError::Overflow)?;
    let v = a.checked_shl(n).ok_or(ExprError::Overflow)?;
    if v >> n == a {
        Ok(v)
    } else {
        Err(ExprError::Overflow)
    }
}

fn shr(a: i64, b: i64) -> Result<i64, ExprError> {
    let n = u32::try_from(b).map_err(|_| ExprError::Overflow)?;
    Ok(a >> n.min(63))
}

fn div(a: i64, b: i64) -> Result<i64, ExprError> {
    if b == 0 {
        return Err(ExprError::DivisionByZero);
    }
    a.checked_div(b).ok_or(ExprError::Overflow)
}

fn rem(a: i64, b: i64) -> Result<i64, ExprError> {
    if b == 0 {
        return Err(ExprError::DivisionByZero);
    }
    a.checked_rem(b).ok_or(ExprError::Overflow)
}

impl<'a> Parser<'a, '_> {
    fn peek(&mut self) -> Option<u8> {
        let bytes = self.text.as_bytes();
        while bytes.get(self.pos).is_some_and(u8::is_ascii_whitespace) {
            self.pos += 1;
        }
        bytes.get(self.pos).copied()
    }

    fn unexpected(&self) -> ExprError {
        match self.text[self.pos..].chars().next() {
            Some(c) => ExprError::Unexpected(c.to_string()),
            None => ExprError::End,
        }
    }

    fn binary(&mut self, level: usize) -> Result<i64, ExprError> {
        let Some(ops) = LEVELS.get(level) else {
            return self.unary();
        };
        let mut value = self.binary(level + 1)?;
        'next: loop {
            self.peek();
            let rest = &self.text[self.pos..];
            for (op, apply) in *ops {
                if rest.starts_with(op) {
                    self.pos += op.len();
                    value = apply(value, self.binary(level + 1)?)?;
                    continue 'next;
                }
            }
            return Ok(value);
        }
    }

    fn unary(&mut self) -> Result<i64, ExprError> {
        match self.peek() {
            Some(b'+') => {
                self.pos += 1;
                self.unary()
            }
            Some(b'-') => {
                self.pos += 1;
                self.unary()?.checked_neg().ok_or(ExprError::Overflow)
            }
            Some(b'~') => {
                self.pos += 1;
                Ok(!self.unary()?)
            }
            Some(b'(') => {
                self.pos += 1;
                let value = self.binary(0)?;
                if self.peek() != Some(b')') {
                    return Err(self.unexpected());
                }
                self.pos += 1;
                Ok(value)
            }
            Some(c) if c.is_ascii_digit() => {
                let token = self.token(|c| c.is_ascii_alphanumeric());
                parse_unsigned(token).ok_or_else(|| ExprError::Unexpected(token.to_string()))
            }
            Some(c) if is_symbol_start(c) => {
                let token = self.token(is_symbol_char);
                (self.symbol)(token)
            }
            _ => Err(self.unexpected()),
        }
    }

    fn token(&mut self, member: fn(u8) -> bool) -> &'a str {
        let start = self.pos;
        let bytes = self.text.as_bytes();
        while bytes.get(self.pos).is_some_and(|&c| member(c)) {
            self.pos += 1;
        }
        &self.text[start..self.pos]
    }
}

/// Value of `text`; `symbol` gives the value of each name.
pub fn eval(
    text: &str,
    symbol: &mut dyn FnMut(&str) -> Result<i64, ExprError>,
) -> Result<i64, ExprError> {
    let mut p = Parser {
        text,
        pos: 0,
        symbol,
    };
    let value = p.binary(0)?;
    match p.peek() {
        None => Ok(value),
        Some(_) => Err(p.unexpected()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value(text: &str) -> Result<i64, ExprError> {
        eval(text, &mut |name| match name {
            "label" => Ok(0x1234),
            "neg" => Ok(-3),
            _ => Err(ExprError::Unknown(name.to_string())),
        })
    }

    #[test]
    fn precedence() {
        assert_eq!(value("1 + 2 * 3"), Ok(7));
        assert_eq!(value("1 | 6 ^ 3 & 5"), Ok(7));
        assert_eq!(value("1 << 2 + 3"), Ok(32));
        assert_eq!(value("0xff & 0x0f << 4"), Ok(0xf0));
        assert_eq!(value("-(2 + 3) * 4"), Ok(-20));
        assert_eq!(value("~0 & 0xffff"), Ok(0xffff));
        assert_eq!(value("10 - 4 - 3"), Ok(3));
    }

    #[test]
    fn symbols() {
        assert_eq!(value("label"), Ok(0x1234));
        assert_eq!(value("label + 4"), Ok(0x1238));
        assert_eq!(value("label & 0xff"), Ok(0x34));
        assert_eq!(value("label >> 8"), Ok(0x12));
        assert_eq!(value("2*neg"), Ok(-6));
        assert_eq!(value("other"), Err(ExprError::Unknown("other".to_string())));
    }

    #[test]
    fn division_truncates() {
        assert_eq!(value("7 / 2"), Ok(3));
        assert_eq!(value("-7 / 2"), Ok(-3));
        assert_eq!(value("-7 % 2"), Ok(-1));
        assert_eq!(value("1 / 0"), Err(ExprError::DivisionByZero));
        assert_eq!(value("1 % 0"), Err(ExprError::DivisionByZero));
    }

    #[test]
    fn rejects() {
        assert!(value("").is_err());
        assert!(value("1 +").is_err());
        assert!(value("(1").is_err());
        assert!(value("1 2").is_err());
        assert!(value("1 < 2").is_err());
        assert!(value("12ab").is_err());
        assert!(value("*r0++").is_err());
        assert!(value("1 << 64").is_err());
    }

    #[test]
    fn numbers() {
        assert_eq!(parse_int("0x10"), Some(16));
        assert_eq!(parse_int(" -0X10 "), Some(-16));
        assert_eq!(parse_int("0b101"), Some(5));
        assert_eq!(parse_int("0o17"), Some(15));
        assert_eq!(parse_int("000"), Some(0));
        assert_eq!(parse_int("010"), None);
        assert_eq!(parse_int("1e3"), None);
        assert_eq!(parse_int(""), None);
    }
}
