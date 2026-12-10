//! Turn a value back into mnemonic lines.

use super::encode::{Encoder, Resolve};
use super::table::{Alt, Node, Operand, Table, table};

fn extract(value: i64, field: &[[u8; 3]]) -> i64 {
    let mut v = 0;
    for &[w, s, d] in field {
        v |= ((value >> d) & ((1 << w) - 1)) << s;
    }
    v
}

/// The 16-bit extension and the count of 8-bit values taken from the
/// extension so far.
type Ext = (i64, u32);

/// Receives the text so far and returns false to stop the enumeration.
type Sink<'s> = &'s mut dyn FnMut(&mut String, Ext) -> bool;

pub struct Decoder<'a> {
    t: &'static Table,
    enc: Encoder<'a>,
    addr: Option<i64>,
    /// Names a branch target address.
    label: Option<&'a dyn Fn(i64) -> String>,
    data_name: Option<&'a dyn Fn(i64) -> Option<String>>,
}

impl<'a> Decoder<'a> {
    /// `symbols` resolves the names that `label` produces.
    pub fn new(
        symbols: &'a dyn Resolve,
        addr: Option<i64>,
        label: Option<&'a dyn Fn(i64) -> String>,
    ) -> Decoder<'a> {
        Decoder {
            t: table(),
            enc: Encoder::new(symbols, addr),
            addr,
            label,
            data_name: None,
        }
    }

    /// Use `name` for the address of a `*addr` operand; the symbols must
    /// resolve the name to the address.
    pub fn with_data_names(mut self, name: &'a dyn Fn(i64) -> Option<String>) -> Decoder<'a> {
        self.data_name = Some(name);
        self
    }

    fn operand(
        &self,
        alt: Alt,
        sub: Option<i64>,
        op: &Operand,
        st: Ext,
        buf: &mut String,
        sink: Sink,
    ) -> bool {
        let mut emit = |text: &str, buf: &mut String| {
            let len = buf.len();
            buf.push_str(text);
            let more = sink(buf, st);
            buf.truncate(len);
            more
        };
        match alt {
            Alt::Keyset(k) => {
                let entries = &self.t.keysets[k].entries;
                let Some(sub) = sub else {
                    let name = if entries.iter().any(|e| e.name.is_empty()) {
                        ""
                    } else {
                        &entries[0].name
                    };
                    return emit(name, buf);
                };
                entries
                    .iter()
                    .filter(|e| e.value == Some(sub))
                    .all(|e| emit(&e.name, buf))
            }
            Alt::Expr(e) => {
                let e = &self.t.exprs[e];
                let (Some(sub), Some(field)) = (sub, &op.field) else {
                    return true;
                };
                let width = field.iter().map(|&[w, s, _]| s + w).max().unwrap_or(0);
                let mut v = sub;
                let signed = e.min.unwrap_or(0) < 0
                    && e.limit().is_some_and(|limit| limit < 1 << (width - 1));
                if signed && v >> (width - 1) != 0 {
                    v -= 1 << width;
                }
                if let Some(rel) = e.reltype {
                    v += self.addr.unwrap_or(0) + rel;
                    if self.addr.is_some() {
                        v = v.rem_euclid(1 << super::PROGRAM_BITS);
                    }
                    if let Some(label) = self.label {
                        return emit(&label(v), buf);
                    }
                } else if let (Some(min), Some(max)) = (e.min, e.limit())
                    && !(min..=max).contains(&v)
                {
                    return true;
                }
                emit(&v.to_string(), buf)
            }
            Alt::Rule(r) => {
                let r = &self.t.rules[r];
                if r.negate {
                    return true;
                }
                let v = sub.unwrap_or(r.init);
                if (v ^ r.init) & !r.field_mask & ((1 << r.bits) - 1) != 0 {
                    return true;
                }
                if sub.is_some() && v >> r.bits != 0 {
                    return true;
                }
                self.rule(&r.syntax, 0, v, st, &r.ext, buf, sink)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn rule(
        &self,
        nodes: &[Node],
        i: usize,
        value: i64,
        st: Ext,
        ext: &[(u8, u8)],
        buf: &mut String,
        sink: Sink,
    ) -> bool {
        let Some(n) = nodes.get(i) else {
            return sink(buf, st);
        };
        let op = match n {
            Node::Lit { text, .. } => {
                let len = buf.len();
                buf.push_str(text);
                let more = self.rule(nodes, i + 1, value, st, ext, buf, sink);
                buf.truncate(len);
                return more;
            }
            Node::Operand(op) => op,
        };
        let mut rest =
            |buf: &mut String, st: Ext| self.rule(nodes, i + 1, value, st, ext, buf, sink);
        if op.field.is_none() && matches!(op.alts[..], [Alt::Expr(_)]) {
            let kind = op
                .param
                .and_then(|p| ext.iter().find(|x| x.1 == p))
                .map(|x| x.0);
            let (ext16, nine) = st;
            let (v, st) = match kind {
                Some(9) => {
                    let b = (ext16 >> (8 * nine)) & 0xFF;
                    (if b & 0x80 != 0 { b - 256 } else { b }, (ext16, nine + 1))
                }
                Some(7) => {
                    let v = if ext16 & 0x8000 != 0 {
                        ext16 - 0x10000
                    } else {
                        ext16
                    };
                    if !(-0x40..=0x3F).contains(&v) {
                        return true;
                    }
                    (v, st)
                }
                Some(1 | 4) => (ext16, st),
                _ => return true,
            };
            // The number follows the name in case the name does not encode,
            // e.g., a name that is also a register.
            let name = if kind == Some(1) {
                self.data_name.and_then(|name| name(v))
            } else {
                None
            };
            for text in name.into_iter().chain([v.to_string()]) {
                let len = buf.len();
                buf.push_str(&text);
                let more = rest(buf, st);
                buf.truncate(len);
                if !more {
                    return false;
                }
            }
            return true;
        }
        let sub = op.field.as_ref().map(|f| extract(value, f));
        op.alts
            .iter()
            .all(|&alt| self.operand(alt, sub, op, st, buf, &mut rest))
    }

    /// `line`, with a size suffix if the assembler would pick another form.
    fn confirm(&self, line: &str, form: usize, value: i64) -> Option<String> {
        let end = line
            .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-')))
            .unwrap_or(line.len());
        let suffixed = match end {
            0 => line.to_string(),
            _ => format!(
                "{}.{}{}",
                &line[..end],
                self.t.forms[form].size,
                &line[end..]
            ),
        };
        for text in [line, &suffixed] {
            let c = self.enc.candidates(text);
            let hit = |x: &super::encode::Candidate| x.form == form && x.value == value;
            if c.first().is_some_and(hit) {
                return Some(text.to_string());
            }
            if !c.iter().any(hit) {
                return None;
            }
        }
        // The assembler encodes this text with another form; keep the reading.
        Some(line.to_string())
    }

    /// One `(line, form index)` for every form that encodes to `value`, in
    /// table order, up to `limit` lines.
    pub fn decode(&self, value: i64, size: u8, limit: usize) -> Vec<(String, usize)> {
        let mut out = Vec::new();
        if size != 24 && size != 48 {
            return out;
        }
        for fi in self.t.forms_matching(value, size) {
            let f = &self.t.forms[fi];
            let mut n = 0;
            let mut found = None;
            let mut buf = String::new();
            self.rule(
                &f.syntax,
                0,
                value,
                (value & 0xFFFF, 0),
                &[],
                &mut buf,
                &mut |line, _| {
                    n += 1;
                    if n > 64 {
                        return false;
                    }
                    found = self.confirm(line, fi, value);
                    found.is_none()
                },
            );
            if let Some(line) = found {
                out.push((line, fi));
            }
            if out.len() >= limit {
                break;
            }
        }
        out
    }
}
