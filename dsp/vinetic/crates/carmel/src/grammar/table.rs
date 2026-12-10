//! The instruction grammar of `data.rs`, indexed.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use super::data;

/// `[width, source bit, destination bit]` triples: `width` bits of an
/// operand's value, from `source bit` up, go to `destination bit` of the
/// enclosing value.
pub type Field = Vec<[u8; 3]>;

pub enum Node {
    Lit { text: String, lower: Vec<u8> },
    Operand(Operand),
}

pub struct Operand {
    pub alts: Vec<Alt>,
    pub field: Option<Field>,
    pub param: Option<u8>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Alt {
    Keyset(usize),
    Expr(usize),
    Rule(usize),
}

pub struct Form {
    /// 24 or 48.
    pub size: u8,
    pub init: i64,
    pub names: Vec<String>,
    pub syntax: Vec<Node>,
    /// Bits that an operand field or the 16-bit extension can change.
    pub field_mask: i64,
}

pub struct Rule {
    pub bits: u8,
    pub init: i64,
    pub syntax: Vec<Node>,
    /// `(kind, parameter)` of the expressions that go to the 16-bit extension.
    pub ext: Vec<(u8, u8)>,
    pub negate: bool,
    pub field_mask: i64,
}

pub struct Entry {
    pub name: String,
    pub lower: Vec<u8>,
    pub value: Option<i64>,
}

pub struct Keyset {
    pub entries: Vec<Entry>,
}

pub struct Expr {
    pub min: Option<i64>,
    pub max: Option<i64>,
    /// The field holds `target - address - reltype`.
    pub reltype: Option<i64>,
}
impl Expr {
    /// Largest value the class takes.  A maximum of 0xffffffff with a
    /// negative minimum marks a signed field.
    pub fn limit(&self) -> Option<i64> {
        match (self.min, self.max) {
            (Some(min), Some(0xFFFF_FFFF)) if min < 0 => Some(-min - 1),
            (_, max) => max,
        }
    }
}

/// A front-end pattern: the mnemonic, the operands of the mnemonic line,
/// and the algebraic syntax that the line reads as.
pub type Frontend = (&'static str, &'static [&'static str], &'static str);

pub struct Table {
    pub forms: Vec<Form>,
    pub rules: Vec<Rule>,
    pub keysets: Vec<Keyset>,
    pub exprs: &'static [Expr],
    pub frontend: &'static [Frontend],
    /// Lowercase register, condition, and function names; an expression
    /// cannot use these as symbols.
    pub reserved: HashSet<String>,
    by_name: HashMap<String, Vec<usize>>,
    by_opcode: [Vec<Vec<usize>>; 2],
}

pub(super) enum RawNode {
    Lit(&'static str),
    /// The alternatives, the field, and the parameter.
    Op(&'static [Alt], &'static [[u8; 3]], Option<u8>),
}

pub(super) struct RawForm {
    pub size: u8,
    pub init: i64,
    pub names: &'static [&'static str],
    pub syntax: &'static [RawNode],
}

pub(super) struct RawRule {
    pub bits: u8,
    pub init: i64,
    pub syntax: &'static [RawNode],
    pub ext: &'static [(u8, u8)],
    pub negate: bool,
}

/// A keyword and its value.
pub(super) type RawEntry = (&'static str, Option<i64>);

fn field_mask(nodes: &[Node]) -> i64 {
    let mut mask = 0;
    for n in nodes {
        if let Node::Operand(Operand {
            field: Some(field), ..
        }) = n
        {
            for &[w, _, d] in field {
                mask |= ((1i64 << w) - 1) << d;
            }
        }
    }
    mask
}

/// The eight most significant bits of an instruction select its bucket in
/// `by_opcode`.
const OPCODE_BITS: u32 = 8;

fn size_index(size: u8) -> usize {
    usize::from(size == 48)
}

impl Table {
    fn load() -> Table {
        let nodes = |syntax: &[RawNode]| -> Vec<Node> {
            syntax
                .iter()
                .map(|n| match *n {
                    RawNode::Lit(text) => Node::Lit {
                        text: text.to_owned(),
                        lower: text.to_ascii_lowercase().into_bytes(),
                    },
                    RawNode::Op(alts, field, param) => Node::Operand(Operand {
                        alts: alts.to_vec(),
                        field: (!field.is_empty()).then(|| field.to_vec()),
                        param,
                    }),
                })
                .collect()
        };

        let forms: Vec<Form> = data::FORMS
            .iter()
            .map(|f| {
                let syntax = nodes(f.syntax);
                let ext = if f.size == 48 { 0xFFFF } else { 0 };
                let field_mask = field_mask(&syntax) | ext;
                Form {
                    size: f.size,
                    init: f.init,
                    names: f.names.iter().map(|&n| n.to_owned()).collect(),
                    syntax,
                    field_mask,
                }
            })
            .collect();
        let rules = data::RULES
            .iter()
            .map(|r| {
                let syntax = nodes(r.syntax);
                Rule {
                    bits: r.bits,
                    init: r.init,
                    ext: r.ext.to_vec(),
                    negate: r.negate,
                    field_mask: field_mask(&syntax),
                    syntax,
                }
            })
            .collect();
        let keysets: Vec<Keyset> = data::KEYSETS
            .iter()
            .map(|entries| Keyset {
                entries: entries
                    .iter()
                    .map(|&(name, value)| Entry {
                        name: name.to_owned(),
                        lower: name.to_ascii_lowercase().into_bytes(),
                        value,
                    })
                    .collect(),
            })
            .collect();

        let mut reserved: HashSet<String> =
            data::KEYWORDS.iter().map(|w| w.to_lowercase()).collect();
        for ks in &keysets {
            for e in &ks.entries {
                let mut chars = e.name.chars();
                let ident = chars
                    .next()
                    .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                    && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
                if ident {
                    reserved.insert(e.name.to_lowercase());
                }
            }
        }

        let mut by_name: HashMap<String, Vec<usize>> = HashMap::new();
        let mut by_opcode = [
            vec![Vec::new(); 1 << OPCODE_BITS],
            vec![Vec::new(); 1 << OPCODE_BITS],
        ];
        for (i, f) in forms.iter().enumerate() {
            for name in &f.names {
                by_name.entry(name.clone()).or_default().push(i);
            }
            let shift = u32::from(f.size) - OPCODE_BITS;
            for (key, bucket) in by_opcode[size_index(f.size)].iter_mut().enumerate() {
                if ((key as i64) << shift ^ f.init)
                    & !f.field_mask
                    & (((1 << OPCODE_BITS) - 1) << shift)
                    == 0
                {
                    bucket.push(i);
                }
            }
        }

        Table {
            forms,
            rules,
            keysets,
            exprs: data::EXPRS,
            frontend: data::FRONTEND,
            reserved,
            by_name,
            by_opcode,
        }
    }
    /// Forms that the mnemonic reaches, in table order, or `None` for a
    /// mnemonic the table does not list.
    pub fn forms_named(&self, mnemonic: &str) -> Option<&[usize]> {
        self.by_name.get(mnemonic).map(Vec::as_slice)
    }

    /// Forms whose fixed bits match `value`, in table order.
    pub fn forms_matching(&self, value: i64, size: u8) -> impl Iterator<Item = usize> + '_ {
        let key = (value >> (u32::from(size) - OPCODE_BITS)) & ((1 << OPCODE_BITS) - 1);
        self.by_opcode[size_index(size)][key as usize]
            .iter()
            .copied()
            .filter(move |&i| {
                let f = &self.forms[i];
                f.size == size && (value ^ f.init) & !f.field_mask == 0
            })
    }
}

/// The grammar, indexed on first use.
pub fn table() -> &'static Table {
    static TABLE: LazyLock<Table> = LazyLock::new(Table::load);
    &TABLE
}
