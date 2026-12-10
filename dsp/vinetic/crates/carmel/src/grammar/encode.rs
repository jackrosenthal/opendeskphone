//! Match a mnemonic line against the grammar.

use super::table::{Alt, Field, Node, Table, table};
use crate::expr::{self, ExprError};

/// Gives the value of a symbol, or `None` while the symbol has no value.
pub trait Resolve {
    fn resolve(&self, name: &str) -> Option<i64>;
}

impl<F: Fn(&str) -> Option<i64>> Resolve for F {
    fn resolve(&self, name: &str) -> Option<i64> {
        self(name)
    }
}

impl<S: std::hash::BuildHasher> Resolve for std::collections::HashMap<String, i64, S> {
    fn resolve(&self, name: &str) -> Option<i64> {
        self.get(name).copied()
    }
}

/// Resolves no symbol.
pub struct NoSymbols;

impl Resolve for NoSymbols {
    fn resolve(&self, _: &str) -> Option<i64> {
        None
    }
}

pub fn insert(mut buf: i64, field: &[[u8; 3]], value: i64) -> i64 {
    for &[width, src, dst] in field {
        buf |= ((value >> src) & ((1 << width) - 1)) << dst;
    }
    buf
}

/// Field triples that place a sub-operand's bits straight into the parent.
fn compose(inner: &[[u8; 3]], outer: &[[u8; 3]]) -> Field {
    let mut out = Vec::new();
    for &[w, s, d] in inner {
        for &[ow, os, od] in outer {
            let lo = d.max(os);
            let hi = (d + w).min(os + ow);
            if lo < hi {
                out.push([hi - lo, s + (lo - d), od + (lo - os)]);
            }
        }
    }
    out
}

/// Index after `lit` in `text` at `pos`.  A space in `lit` needs a space in
/// `text`; `text` may have extra spaces between the other characters.
fn literal(text: &[u8], mut pos: usize, lit: &[u8]) -> Option<usize> {
    for &c in lit {
        if c != b' ' {
            while text.get(pos) == Some(&b' ') {
                pos += 1;
            }
        }
        if text.get(pos)?.to_ascii_lowercase() != c {
            return None;
        }
        pos += 1;
    }
    Some(pos)
}

/// Index after the expression that starts at `text[pos]`.
fn expr_end(text: &[u8], pos: usize) -> usize {
    let mut depth = 0;
    let mut i = pos;
    while let Some(&c) = text.get(i) {
        match c {
            b'(' => depth += 1,
            b')' if depth == 0 => break,
            b')' => depth -= 1,
            b',' | b' ' | b'#' if depth == 0 => break,
            _ => {}
        }
        i += 1;
    }
    i
}

#[derive(Clone, Default)]
struct State {
    value: i64,
    /// Expression text by parameter number; `None` for another operand kind.
    params: Vec<(u8, Option<String>)>,
    ext: Vec<(u8, String)>,
    exprs: Vec<(usize, Field, String)>,
}

impl State {
    fn new(value: i64) -> State {
        State {
            value,
            ..State::default()
        }
    }

    fn param(&self, n: u8) -> Option<&str> {
        self.params
            .iter()
            .rev()
            .find(|(p, _)| *p == n)?
            .1
            .as_deref()
    }
}

struct Match {
    pos: usize,
    st: State,
}

/// One way to encode a line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Candidate {
    /// 24 or 48.
    pub size: u8,
    /// Index of the form in the table.
    pub form: usize,
    pub value: i64,
    /// Bits that depend on symbols without a value.
    pub mask: i64,
}

pub struct Encoder<'a> {
    t: &'static Table,
    symbols: &'a dyn Resolve,
    /// Address of the instruction, for relative operands.
    pub addr: Option<i64>,
}

fn mnemonic(line: &str) -> &str {
    let line = line.trim_start();
    let end = line
        .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')))
        .unwrap_or(line.len());
    &line[..end]
}

impl<'a> Encoder<'a> {
    pub fn new(symbols: &'a dyn Resolve, addr: Option<i64>) -> Encoder<'a> {
        Encoder {
            t: table(),
            symbols,
            addr,
        }
    }

    fn seq(
        &self,
        nodes: &[Node],
        i: usize,
        text: &[u8],
        pos: usize,
        st: &State,
        out: &mut Vec<Match>,
    ) {
        let Some(n) = nodes.get(i) else {
            out.push(Match {
                pos,
                st: st.clone(),
            });
            return;
        };
        let op = match n {
            Node::Lit { lower, .. } => {
                if let Some(end) = literal(text, pos, lower) {
                    self.seq(nodes, i + 1, text, end, st, out);
                }
                return;
            }
            Node::Operand(op) => op,
        };
        for &alt in &op.alts {
            match alt {
                Alt::Keyset(k) => {
                    for e in &self.t.keysets[k].entries {
                        let Some(end) = literal(text, pos, &e.lower) else {
                            continue;
                        };
                        let mut s = st.clone();
                        if let (Some(field), Some(v)) = (&op.field, e.value) {
                            s.value = insert(s.value, field, v);
                        }
                        if let Some(p) = op.param {
                            s.params.push((p, None));
                        }
                        self.seq(nodes, i + 1, text, end, &s, out);
                    }
                }
                Alt::Expr(e) => {
                    let end = expr_end(text, pos);
                    // The slice ends at ASCII delimiters, so the text is valid UTF-8.
                    let src = String::from_utf8_lossy(&text[pos..end]).trim().to_string();
                    if src.is_empty() {
                        continue;
                    }
                    let mut s = st.clone();
                    if let Some(field) = &op.field {
                        s.exprs.push((e, field.clone(), src.clone()));
                    }
                    if let Some(p) = op.param {
                        s.params.push((p, Some(src)));
                    }
                    self.seq(nodes, i + 1, text, end, &s, out);
                }
                Alt::Rule(r) => {
                    let rule = &self.t.rules[r];
                    let mut subs = Vec::new();
                    self.seq(
                        &rule.syntax,
                        0,
                        text,
                        pos,
                        &State::new(rule.init),
                        &mut subs,
                    );
                    'sub: for m in subs {
                        let mut s = st.clone();
                        s.ext.extend(m.st.ext.iter().cloned());
                        for &(kind, param) in &rule.ext {
                            let src = if rule.negate && param == 0 {
                                m.st.param(1).map(|p| format!("-({p})"))
                            } else {
                                m.st.param(param).map(str::to_string)
                            };
                            let Some(src) = src else { continue 'sub };
                            s.ext.push((kind, src));
                        }
                        // Expressions placed in the operand move with the operand.
                        if let Some(field) = &op.field {
                            s.value = insert(s.value, field, m.st.value);
                            s.exprs.extend(
                                m.st.exprs
                                    .into_iter()
                                    .map(|(e, f, x)| (e, compose(&f, field), x)),
                            );
                        }
                        if let Some(p) = op.param {
                            s.params.push((p, None));
                        }
                        self.seq(nodes, i + 1, text, m.pos, &s, out);
                    }
                }
            }
        }
    }

    /// `(value, known)` of an expression; when a symbol has no value, every
    /// symbol counts as 0.
    fn value(&self, src: &str) -> Result<(i64, bool), ExprError> {
        let mut known = true;
        let v = expr::eval(src, &mut |name| {
            if self.t.reserved.contains(&name.to_lowercase()) {
                return Err(ExprError::Reserved(name.to_string()));
            }
            Ok(self.symbols.resolve(name).unwrap_or_else(|| {
                known = false;
                0
            }))
        })?;
        if known {
            return Ok((v, true));
        }
        Ok((expr::eval(src, &mut |_| Ok(0))?, false))
    }

    /// `(value, known)` of an operand expression, or `None` when out of range.
    fn resolve(&self, ident: usize, src: &str) -> Option<(i64, bool)> {
        let e = &self.t.exprs[ident];
        let (mut v, known) = self.value(src).ok()?;
        if let Some(rel) = e.reltype {
            match self.addr {
                Some(addr) if known => v = super::displacement(addr + rel, v),
                _ => return Some((0, false)),
            }
        } else if !known {
            // A relocatable value only fits a field that takes any 16-bit value.
            if e.max.unwrap_or(0xFFFF) - e.min.unwrap_or(0) < 0xFFFF && !is_folded(src) {
                return None;
            }
            return Some((0, false));
        }
        if let (Some(min), Some(max)) = (e.min, e.limit())
            && !(min..=max).contains(&v)
        {
            return None;
        }
        Some((v, true))
    }

    fn finish(&self, m: &Match) -> Option<(i64, i64)> {
        let mut v = m.st.value;
        let mut mask = 0;
        for (ident, field, src) in &m.st.exprs {
            let (x, known) = self.resolve(*ident, src)?;
            if !known {
                mask = insert(mask, field, -1);
            }
            v = insert(v, field, x);
        }
        let mut units = 0;
        let mut nine = 0;
        let mut wide = None;
        let ext: Vec<_> =
            m.st.ext
                .iter()
                .map(|(kind, src)| Some((*kind, self.value(src).ok()?)))
                .collect();
        for item in ext {
            let (kind, (x, known)) = item?;
            if !known {
                mask |= if kind == 9 {
                    0xFF << (8 * nine)
                } else {
                    0xFFFF
                };
            }
            let (lo, hi) = match kind {
                9 => {
                    if !(-0x80..=0x7F).contains(&x) {
                        return None;
                    }
                    v |= (x & 0xFF) << (8 * nine);
                    nine += 1;
                    units += 1;
                    continue;
                }
                7 => (-0x40, 0x3F),
                4 => (-0x8000, 0xFFFF),
                1 => (0, 0xFFFF),
                _ => continue,
            };
            if !(lo..=hi).contains(&x) {
                return None;
            }
            // Two operands with the same value share the extension.
            match wide {
                None => {
                    units += 2;
                    wide = Some(x & 0xFFFF);
                    v |= x & 0xFFFF;
                }
                Some(w) if w != x & 0xFFFF => return None,
                Some(_) => {}
            }
        }
        (units <= 2).then_some((v, mask))
    }

    /// Every encoding of `line`, the one the assembler picks first: by
    /// size, then by table order.
    pub fn candidates(&self, line: &str) -> Vec<Candidate> {
        let line = line.trim();
        let mn = mnemonic(line).to_lowercase();
        let all: Vec<usize>;
        // The table lists update_sr1 under "update", so a mnemonic that the
        // table does not name tries every form.
        let forms = match self.t.forms_named(&mn) {
            Some(forms) => forms,
            None if mn.is_empty() => &[],
            None => {
                all = (0..self.t.forms.len()).collect();
                &all
            }
        };
        let mut out = Vec::new();
        let mut matches = Vec::new();
        for &fi in forms {
            let f = &self.t.forms[fi];
            matches.clear();
            self.seq(
                &f.syntax,
                0,
                line.as_bytes(),
                0,
                &State::new(f.init),
                &mut matches,
            );
            for m in &matches {
                if m.pos != line.len() {
                    continue;
                }
                if let Some((value, mask)) = self.finish(m) {
                    out.push(Candidate {
                        size: f.size,
                        form: fi,
                        value,
                        mask,
                    });
                }
            }
        }
        out.sort_by_key(|c| c.size);
        out
    }

    /// The encoding the assembler picks for `line`.
    pub fn encode(&self, line: &str) -> Option<Candidate> {
        self.candidates(line).into_iter().next()
    }
}

/// The assembler's `-dm` output prints an expression that the front end
/// folded as `_.En._`; such a name is a constant.
fn is_folded(src: &str) -> bool {
    src.strip_prefix("_.E")
        .and_then(|s| s.strip_suffix("._"))
        .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|c| c.is_ascii_digit()))
}
