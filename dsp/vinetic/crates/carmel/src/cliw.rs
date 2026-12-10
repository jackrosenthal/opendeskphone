//! CLIW definitions: the 96-bit entries of the CLIW memory.
//!
//! Text uses the algebraic syntax with the memory operands numbered as the
//! hardware sees them: `*maN` is pointer slot N of the reference line.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use regex::Regex;
use thiserror::Error;

const NONE5: u32 = 0x1F;
const NONE4: u32 = 0xF;
const FF1: u32 = 6;
const FF12: u32 = 0x17;

/// Name of a 5-bit operand code.
fn r5(code: u32) -> Option<String> {
    Some(match code {
        0..=5 => format!("a{code}l"),
        6 => "ff1".to_string(),
        7 => "ff2".to_string(),
        8..=13 => format!("a{}h", code - 8),
        16..=21 => format!("a{}", code - 16),
        FF12 => "ff12".to_string(),
        0x18..=0x1B => format!("*ma{}", code - 0x17),
        0x1E => "btr".to_string(),
        _ => return None,
    })
}

/// Name of a 4-bit operand code.
fn r4(code: u32) -> Option<String> {
    Some(match code {
        0..=3 => format!("a{code}l"),
        4..=7 => format!("a{}h", code - 4),
        8..=11 => format!("*ma{}", code - 7),
        12 => "ff1".to_string(),
        13 => "ff2".to_string(),
        _ => return None,
    })
}

fn c5(name: &str) -> Option<u32> {
    (0..32).find(|&code| r5(code).as_deref() == Some(name))
}

fn c4(name: &str) -> Option<u32> {
    (0..16).find(|&code| r4(code).as_deref() == Some(name))
}

struct Form {
    op: u32,
    template: String,
    pattern: Regex,
}

const OPERAND: &str = r"\*(?:\(long\*\))?ma[1-4]|a[0-5][lh]?|ff12|ff1|ff2|btr[12]";

fn compile(forms: Vec<(u32, String)>) -> Vec<Form> {
    forms
        .into_iter()
        .map(|(op, template)| {
            let mut pattern = String::from("^");
            let mut rest = template.replace(' ', "");
            while let Some(start) = rest.find('{') {
                pattern.push_str(&regex::escape(&rest[..start]));
                let name = &rest[start + 1..start + 2];
                pattern.push_str(&match name {
                    "d" => format!(r"(?P<d>{OPERAND}|\*(?:\(long\*\))?ma[12]=a[01]h?)"),
                    "x" => format!(r"(?P<x>{OPERAND}|x[12])"),
                    "f" => "(?P<f>ff1)".to_string(),
                    _ => format!(r"(?P<{name}>{OPERAND})"),
                });
                rest = rest[start + 3..].to_string();
            }
            pattern.push_str(&regex::escape(&rest));
            pattern.push('$');
            Form {
                op,
                template,
                pattern: Regex::new(&pattern).unwrap(),
            }
        })
        .collect()
}

// Placeholders: {d} destination, {a} addend, {x} and {y} multiplier inputs,
// {m} an operand that goes in the addend or the second multiplier field.
static MAC: LazyLock<Vec<Form>> = LazyLock::new(|| {
    let product = |base: u32| match base {
        0x00 => "round({a} + {p})",
        0x01 => "round({a} - {p})",
        0x07 => "({a} >> 16) + {p}",
        0x10 => "{p}",
        0x15 => "round({p})",
        0x18 => "{a} + {p}",
        _ => "{a} - {p}",
    };
    // (opcode, base opcode, s1 unsigned, s2 unsigned)
    let mut unsigned = vec![(0x00, 0x00, 0, 0), (0x01, 0x01, 0, 0), (0x15, 0x15, 0, 0)];
    unsigned.extend([(0x07, 0x07, 0, 0), (0x02, 0x07, 0, 1), (0x03, 0x07, 1, 0)]);
    for base in [0x10, 0x18, 0x1C] {
        unsigned.extend((0..4).map(|n| (base + n, base, n >> 1, n & 1)));
    }
    unsigned.sort();
    let mut forms = vec![(0x0F, "nop".to_string()), (0x0F, "{d} = 0".to_string())];
    for (op, base, u1, u2) in unsigned {
        let cast = |u| if u == 1 { "(unsigned)" } else { "" };
        let p = format!("{}{{x}} * {}{{y}}", cast(u1), cast(u2));
        forms.push((op, format!("{{d}} = {}", product(base).replace("{p}", &p))));
    }
    for (op, template) in [
        (0x05, "{d} = {a} + {y}"),
        (0x08, "{d} = {a} - {y}"),
        (0x06, "{d} = round({a})"),
        (0x18, "{d} = inc({m})"),
        (0x1C, "{d} = dec({m})"),
        (0x04, "{d} = {m}"),
    ] {
        forms.push((op, template.to_string()));
    }
    compile(forms)
});

// {a} and {b} are the two source fields; {f} is ff1 in the b field.
static ALU: LazyLock<Vec<Form>> = LazyLock::new(|| {
    let forms = [
        (0x1F, "nop"),
        (0x1F, "{d} = 0"),
        (0x00, "{d} = {a} - {b}"),
        (0x01, "{d} = {b} - {a}"),
        (0x02, "{d} = {a} - {b} - borrow"),
        (0x03, "{d} = {b} - {a} - borrow"),
        (0x04, "cmp({a}, {b})"),
        (0x05, "cmpu({a}, {b})"),
        (0x07, "{b} /= {a}"),
        (0x08, "{d} = {a} - (unsigned){b}"),
        (0x09, "{d} = dec({a})"),
        (0x0B, "{d} = {a} - ({b} << 16)"),
        (0x0C, "{d} = ({a} - {b}) >> 1"),
        (0x0D, "{d} = sub2({a}, {b})"),
        (0x0E, "{d} = neg({a})"),
        (0x0F, "{d} = min2({a}, {b})"),
        (0x10, "{d} = minbtr({a}, {b})"),
        (0x11, "{d} = minbtr((unsigned){a}, (unsigned){b})"),
        (0x12, "{d} = round({a} - {b})"),
        (0x13, "{d} = round({b} - {a})"),
        (0x14, "{d} = min({a}, {b})"),
        (0x15, "{d} = min((unsigned){a}, (unsigned){b})"),
        (0x16, "{d} = minm({a}, {b})"),
        (0x17, "{d} = minm((unsigned){a}, (unsigned){b})"),
        (0x18, "{d} = maxbtr({a}, {b})"),
        (0x19, "{d} = maxbtr((unsigned){a}, (unsigned){b})"),
        (0x1A, "{d} = maxm({a}, {b})"),
        (0x1B, "{d} = maxm((unsigned){a}, (unsigned){b})"),
        (0x1C, "{d} = max({a}, {b})"),
        (0x1D, "{d} = max((unsigned){a}, (unsigned){b})"),
        (0x1E, "{d} = max2({a}, {b})"),
        (0x20, "{d} = {a} + {b}"),
        (0x21, "{d} = {a} + {b} + carry"),
        (0x22, "{d} = {a} + abs({b})"),
        (0x23, "{d} = abs({a}) + {b}"),
        (0x24, "{d} = {a}"),
        (0x25, "{d} = not({a})"),
        (0x26, "{d} = round({a})"),
        (0x27, "{d} = lim({a})"),
        (0x28, "{d} = add2({a}, {b})"),
        (0x29, "{d} = {a} + (unsigned){b}"),
        (0x2A, "{d} = {a} + ({b} << 16)"),
        (0x2C, "{d} = ({a} + {b}) >> 1"),
        (0x2D, "{d} = inc({a})"),
        (0x2E, "{d} = round({a} + {b})"),
        (0x2F, "{d} = abs({a})"),
        (0x31, "{d} = {a} & {b}"),
        (0x32, "testbf0({a}, {b})"),
        (0x33, "testbf1({a}, {b})"),
        (0x34, "{d} = {a} | {b}"),
        (0x36, "{d} = {a} ^ {b}"),
        (0x38, "{d} = (unsigned){a} << {b}"),
        (0x39, "{d} = {a} << {b}"),
        (0x3A, "{d} = extracts({a}, ff2, {f})"),
        (0x3A, "{d} = extracts({a}, {b})"),
        (0x3B, "{d} = extractz({a}, ff2, {f})"),
        (0x3B, "{d} = extractz({a}, {b})"),
        (0x3C, "insert({d}, {a}, ff2, {f})"),
        (0x3C, "insert({d}, {a}, {b})"),
        (0x3D, "{d} = exp({a})"),
        (0x3E, "{d} = rol({a})"),
        (0x3F, "{d} = ror({a})"),
    ];
    compile(
        forms
            .into_iter()
            .map(|(op, t)| (op, t.to_string()))
            .collect(),
    )
});

/// The syntax templates of the MAC and of the ALU sub-instructions, with
/// one-letter placeholders such as `{d}` for the operands.
pub fn templates() -> [Vec<&'static str>; 2] {
    [&MAC, &ALU].map(|forms| forms.iter().map(|f| f.template.as_str()).collect())
}

/// Opcodes 0x01, 0x03, 0x13, and 0x23 are the reversed forms the assembler
/// uses to keep ff12 and long memory operands out of the b field.
const REVERSIBLE: [u32; 4] = [0x00, 0x02, 0x12, 0x22];
const REVERSED: [u32; 4] = [0x01, 0x03, 0x13, 0x23];

#[derive(Debug, Error, PartialEq, Eq)]
#[error("{0}")]
pub struct Unknown(String);

/// A MAC sub-instruction's fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mac {
    pub op: u32,
    pub s1: u32,
    pub s2: u32,
    pub addend: u32,
    pub dest: u32,
}

/// An ALU sub-instruction's fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Alu {
    pub op: u32,
    pub a: u32,
    pub b: u32,
    pub dest: u32,
}

/// The six slot fields of a 96-bit definition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fields {
    pub mac1: Mac,
    pub alu1: Alu,
    pub mac2: Mac,
    pub alu2: Alu,
    pub mov1: u32,
    pub mov2: u32,
}

impl Fields {
    pub fn split(value: u128) -> Fields {
        let half = |h: u64| {
            let (mac, alu) = ((h >> 24) as u32, ((h >> 3) & 0x1F_FFFF) as u32);
            let mac = Mac {
                op: mac >> 18,
                s1: (mac >> 14) & 15,
                s2: (mac >> 10) & 15,
                addend: (mac >> 5) & 31,
                dest: mac & 31,
            };
            let alu = Alu {
                op: alu >> 15,
                a: (alu >> 10) & 31,
                b: (alu >> 5) & 31,
                dest: alu & 31,
            };
            (mac, alu, (h & 7) as u32)
        };
        let (mac1, alu1, mov1) = half((value >> 49) as u64 & ((1 << 47) - 1));
        let (mac2, alu2, mov2) = half(value as u64 & ((1 << 47) - 1));
        Fields {
            mac1,
            alu1,
            mac2,
            alu2,
            mov1,
            mov2,
        }
    }

    pub fn join(&self) -> u128 {
        let half = |m: Mac, a: Alu, v: u32| {
            let mac = u128::from(m.op << 18 | m.s1 << 14 | m.s2 << 10 | m.addend << 5 | m.dest);
            let alu = u128::from(a.op << 15 | a.a << 10 | a.b << 5 | a.dest);
            (mac << 21 | alu) << 3 | u128::from(v)
        };
        half(self.mac1, self.alu1, self.mov1) << 49 | half(self.mac2, self.alu2, self.mov2)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Slot {
    Mac(Mac),
    Alu(Alu),
}

fn name5(code: u32, unit: u32) -> Option<String> {
    let name = r5(code)?;
    Some(if name == "btr" {
        format!("btr{unit}")
    } else {
        name
    })
}

fn code(table: fn(&str) -> Option<u32>, text: &str, unit: u32) -> Option<u32> {
    if text == format!("btr{unit}") {
        return table("btr");
    }
    table(&text.replace("(long*)", ""))
}

fn dest_name(code: u32, unit: u32) -> Option<String> {
    // 0x1c and 0x1d store to *ma1 and *ma2 and also load the unit's
    // accumulator: a0 for MAC1 and ALU1, a1 for MAC2 and ALU2.
    if code == 0x1C || code == 0x1D {
        return Some(format!("*ma{} = a{}", code - 0x1B, unit - 1));
    }
    name5(code, unit)
}

fn dest_code(text: &str, unit: u32) -> Option<u32> {
    static DOUBLE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^\*ma([12])=a([01])h?$").unwrap());
    let text = text.replace("(long*)", "");
    if let Some(m) = DOUBLE.captures(&text) {
        let (ma, acc): (u32, u32) = (m[1].parse().unwrap(), m[2].parse().unwrap());
        return (acc == unit - 1).then_some(0x1B + ma);
    }
    code(c5, &text, unit)
}

fn is_short_memory(text: &str) -> bool {
    matches!(text.as_bytes(), [b'*', b'm', b'a', d] if d.is_ascii_digit())
}

/// Fields of one MAC or ALU sub-instruction.
fn encode_slot(mac: bool, text: &str, unit: u32) -> Option<Slot> {
    let text: String = text.chars().filter(|c| !matches!(c, ' ' | '\t')).collect();
    let forms: &[Form] = if mac { &MAC } else { &ALU };
    'form: for form in forms {
        let Some(m) = form.pattern.captures(&text) else {
            continue;
        };
        let g = |name: &str| m.name(name).map(|g| g.as_str());
        let (mut d, mut a, mut b, mut x, mut y) = (NONE5, NONE5, NONE5, NONE4, NONE4);
        let set = |field: &mut u32, value: Option<u32>| match value {
            Some(v) => {
                *field = v;
                true
            }
            None => false,
        };
        if let Some(t) = g("d")
            && !set(&mut d, dest_code(t, unit))
        {
            continue;
        }
        for (field, key) in [(&mut a, "a"), (&mut b, "b")] {
            if let Some(t) = g(key)
                && !set(field, code(c5, t, unit))
            {
                continue 'form;
            }
        }
        if g("f").is_some() {
            b = FF1;
        }
        if !mac
            && REVERSIBLE.contains(&form.op)
            && (b == FF12 || g("b").is_some_and(|t| t.contains("long")))
        {
            continue;
        }
        if let Some(t) = g("x")
            && t != format!("x{unit}")
            && !set(&mut x, code(c4, t, unit))
        {
            continue;
        }
        if let Some(t) = g("y")
            && !set(&mut y, code(c4, t, unit))
        {
            continue;
        }
        if let Some(t) = g("m") {
            // ff1, ff2, and 16-bit memory operands use the multiplier path.
            let ok = if t == "ff1" || t == "ff2" || is_short_memory(t) {
                set(&mut y, c4(t))
            } else {
                set(&mut a, code(c5, t, unit))
            };
            if !ok {
                continue;
            }
        }
        if form.template == "{b} /= {a}" {
            d = b;
        }
        return Some(if mac {
            Slot::Mac(Mac {
                op: form.op,
                s1: x,
                s2: y,
                addend: a,
                dest: d,
            })
        } else {
            Slot::Alu(Alu {
                op: form.op,
                a,
                b,
                dest: d,
            })
        });
    }
    None
}

fn fill(template: &str, value: impl Fn(char) -> Option<String>) -> Option<String> {
    let mut out = String::new();
    let mut chars = template.chars();
    while let Some(c) = chars.next() {
        if c == '{' {
            out.push_str(&value(chars.next()?)?);
            chars.next();
        } else {
            out.push(c);
        }
    }
    Some(out)
}

fn long_cast(name: &str) -> (String, u8) {
    let n = &name[name.len() - 1..];
    (format!("*(long*)ma{n}"), n.parse().unwrap_or(0))
}

/// Text for one slot and the memory operand that needs a `(long*)` cast.
fn decode_slot(fields: Slot, unit: u32) -> Result<(String, Option<u8>), Unknown> {
    // The cast is the only way to write a 32-bit load in a MAC slot or a
    // reversed ALU opcode.
    let (mac, op, forms): (bool, u32, &[Form]) = match fields {
        Slot::Mac(m) => (true, m.op, &MAC),
        Slot::Alu(a) => (false, a.op, &ALU),
    };
    for form in forms.iter().filter(|f| f.op == op) {
        let mut need = None;
        let text = match fields {
            Slot::Mac(f) => {
                let a = name5(f.addend, unit);
                let y = r4(f.s2);
                let mut m = if f.s2 == NONE4 { a.clone() } else { y.clone() };
                if let Some(name) = a.as_ref().filter(|a| {
                    form.template.contains("{m}") && f.s2 == NONE4 && a.starts_with('*')
                }) {
                    let (text, n) = long_cast(name);
                    (m, need) = (Some(text), Some(n));
                }
                fill(&form.template, |key| match key {
                    'd' => dest_name(f.dest, unit),
                    'a' => a.clone(),
                    'x' if f.s1 == NONE4 => Some(format!("x{unit}")),
                    'x' => r4(f.s1),
                    'y' => y.clone(),
                    _ => m.clone(),
                })
            }
            Slot::Alu(f) => {
                let mut a = name5(f.a, unit);
                if let Some(name) = a
                    .as_ref()
                    .filter(|a| REVERSED.contains(&op) && a.starts_with('*'))
                {
                    let (text, n) = long_cast(name);
                    (a, need) = (Some(text), Some(n));
                }
                fill(&form.template, |key| match key {
                    'd' => dest_name(f.dest, unit),
                    'a' => a.clone(),
                    'b' => name5(f.b, unit),
                    _ => (f.b == FF1).then(|| "ff1".to_string()),
                })
            }
        };
        if let Some(text) = text
            && encode_slot(mac, &text, unit) == Some(fields)
        {
            return Ok((text, need));
        }
    }
    let (name, values) = match fields {
        Slot::Mac(m) => ("MAC", vec![m.op, m.s1, m.s2, m.addend, m.dest]),
        Slot::Alu(a) => ("ALU", vec![a.op, a.a, a.b, a.dest]),
    };
    let values: Vec<String> = values.iter().map(|x| format!("{x:x}")).collect();
    Err(Unknown(format!("{name}{unit} fields {}", values.join(" "))))
}

fn mov(unit: u32, code: u32) -> Result<String, Unknown> {
    match code {
        0 => Ok("nop".to_string()),
        2 | 3 => Ok(format!("ce{unit} = {}", code - 2)),
        4.. => Ok(format!("ff{unit} = *ma{}", code - 3)),
        _ => Err(Unknown(format!("MOV{unit} code {code}"))),
    }
}

fn encode_mov(text: &str, unit: u32) -> Option<u32> {
    static CE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^ce([12])=([01])$").unwrap());
    static FF: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^ff([12])=\*(?:\(long\*\))?ma([1-4])$").unwrap());
    let text = text.replace(' ', "");
    if text == "nop" {
        return Some(0);
    }
    let number = |m: &regex::Captures, i: usize| m[i].parse::<u32>().unwrap();
    if let Some(m) = CE.captures(&text).filter(|m| number(m, 1) == unit) {
        return Some(2 + number(&m, 2));
    }
    let m = FF.captures(&text).filter(|m| number(m, 1) == unit)?;
    Some(3 + number(&m, 2))
}

/// The six sub-instructions of a 96-bit definition as source text, and the
/// set of memory operands written with a `(long*)` cast.  `long` lists the
/// operands that the reference lines pass as `(long*)`; a 32-bit load in a
/// MAC slot adds its operand.
pub fn slots(value: u128, long: &BTreeSet<u8>) -> Result<(Vec<String>, BTreeSet<u8>), Unknown> {
    static MEMORY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\*ma(\d)").unwrap());
    if value >> 96 != 0 || value & (3 << 47) != 0 {
        return Err(Unknown("bits 47 and 48 are not zero".to_string()));
    }
    let f = Fields::split(value);
    let parts = [
        decode_slot(Slot::Mac(f.mac1), 1)?,
        decode_slot(Slot::Alu(f.alu1), 1)?,
        decode_slot(Slot::Mac(f.mac2), 2)?,
        decode_slot(Slot::Alu(f.alu2), 2)?,
    ];
    let mut long = long.clone();
    long.extend(parts.iter().filter_map(|(_, need)| *need));
    let mut text: Vec<String> = parts.into_iter().map(|(t, _)| t).collect();
    text.push(mov(1, f.mov1)?);
    text.push(mov(2, f.mov2)?);
    let text = text
        .iter()
        .map(|t| {
            MEMORY
                .replace_all(t, |m: &regex::Captures| {
                    if long.contains(&m[1].parse().unwrap()) {
                        format!("*(long*)ma{}", &m[1])
                    } else {
                        m[0].to_string()
                    }
                })
                .into_owned()
        })
        .collect();
    Ok((text, long))
}

/// Source text of a 96-bit definition: `MAC1 || ALU1 || MAC2 || ALU2 ||
/// MOV1 || MOV2`, without trailing nops.
pub fn decode_definition(value: u128, long: &BTreeSet<u8>) -> Result<String, Unknown> {
    decode_conditional(value, long, 0)
}

/// [`decode_definition`] as a reference line with these flags runs the
/// definition: flag 1 makes ALU1 conditional and flag 2 MAC1, on `ce1`;
/// flag 4 ALU2 and flag 8 MAC2, on `ce2`.
pub fn decode_conditional(value: u128, long: &BTreeSet<u8>, flags: u8) -> Result<String, Unknown> {
    let (mut s, _) = slots(value, long)?;
    for (slot, flag, ce) in [(0, 2, 1), (1, 1, 1), (2, 8, 2), (3, 4, 2)] {
        if flags & flag != 0 {
            s[slot] = format!("ifexe(ce{ce}) {}", s[slot]);
        }
    }
    while s.len() > 1 && s.last().is_some_and(|t| t == "nop") {
        s.pop();
    }
    Ok(s.join(" || "))
}

const SLOT_NAMES: [&str; 6] = ["MAC1", "ALU1", "MAC2", "ALU2", "MOV1", "MOV2"];

/// The 96-bit definition for source text in hardware operand numbering.
/// Operands are encoded in the order written.
pub fn encode_definition(text: &str) -> Result<u128, Unknown> {
    let parts: Vec<&str> = text
        .trim()
        .trim_end_matches(';')
        .split("||")
        .map(str::trim)
        .collect();
    if parts.len() > 6 {
        return Err(Unknown("more than six sub-instructions".to_string()));
    }
    let part = |i: usize| parts.get(i).copied().unwrap_or("nop");
    let fail = |i: usize| Unknown(format!("{}: {}", SLOT_NAMES[i], part(i)));
    let mac = |i: usize, unit| match encode_slot(true, part(i), unit) {
        Some(Slot::Mac(m)) => Ok(m),
        _ => Err(fail(i)),
    };
    let alu = |i: usize, unit| match encode_slot(false, part(i), unit) {
        Some(Slot::Alu(a)) => Ok(a),
        _ => Err(fail(i)),
    };
    let fields = Fields {
        mac1: mac(0, 1)?,
        alu1: alu(1, 1)?,
        mac2: mac(2, 2)?,
        alu2: alu(3, 2)?,
        mov1: encode_mov(part(4), 1).ok_or_else(|| fail(4))?,
        mov2: encode_mov(part(5), 2).ok_or_else(|| fail(5))?,
    };
    Ok(fields.join())
}

/// The operand types of a definition's header, e.g., `long, int, int` for
/// a definition that uses `*(long*)ma1`, `*ma3`, and `*ma4`.
pub fn header(text: &str) -> String {
    static LONG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\(long\*\)ma(\d)").unwrap());
    static ANY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"ma(\d)").unwrap());
    let numbers = |re: &Regex| -> BTreeSet<u32> {
        re.captures_iter(text)
            .map(|m| m[1].parse().unwrap())
            .collect()
    };
    let long = numbers(&LONG);
    let last = numbers(&ANY).last().copied().unwrap_or(0);
    let mut types = Vec::new();
    let mut n = 1;
    while n <= last {
        let is_long = long.contains(&n);
        types.push(if is_long { "long" } else { "int" });
        n += if is_long { 2 } else { 1 };
    }
    types.join(", ")
}

/// A complete definition in the algebraic syntax.
pub fn source(name: &str, value: u128, long: &BTreeSet<u8>) -> Result<String, Unknown> {
    let text = decode_definition(value, long)?;
    Ok(format!(
        "cliw {name}({})\n{{\n\t{text};\n}}\n",
        header(&text)
    ))
}

/// The definition held in two 48-bit program words: entry N is the word at
/// CLIW base + 4N (MAC2, ALU2, MOV2) and the word at + 4N + 2 (MAC1, ALU1,
/// MOV1).
pub fn from_words(low: u64, high: u64) -> u128 {
    u128::from(high) << 48 | u128::from(low)
}

/// The six image words of a definition, as program memory holds entry N:
/// the 48-bit word at CLIW base + 4N, then the one at + 4N + 2, each as
/// the three 16-bit words of a 48-bit instruction.
pub fn to_image(value: u128) -> [u16; 6] {
    let [a, b, c] = crate::Word::Long(value as u64 & 0xFFFF_FFFF_FFFF).pack();
    let [d, e, f] = crate::Word::Long((value >> 48) as u64).pack();
    [a, b, c, d, e, f]
}

/// The definition in six image words; the inverse of [`to_image`].
pub fn from_image(words: &[u16; 6]) -> u128 {
    let word48 = |w: &[u16]| {
        let [w0, w1, w2] = [w[0], w[1], w[2]].map(u64::from);
        (w2 << 32) | ((w1 >> 8) << 24) | ((w1 & 0xFF) << 16) | w0
    };
    from_words(word48(&words[..3]), word48(&words[3..]))
}

/// Entries of the CLIW memory.
pub const ENTRIES: usize = 256;

/// A table of definitions: by index for the CLIW memory, and by name for
/// definitions whose index a program allocates.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Table {
    pub indices: std::collections::BTreeMap<usize, u128>,
    pub names: std::collections::BTreeMap<String, u128>,
}

/// A table from lines `KEY: DEFINITION`, where the key is an index, e.g.,
/// `0x12: a3 = a3 + *ma1 * *ma2`, or a name of lowercase letters, digits,
/// and `_`, e.g., `lms: ...`.  Text after `#` is a comment.
pub fn parse_table(text: &str) -> Result<Table, Unknown> {
    static NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z_][a-z0-9_]*$").unwrap());
    let mut table = Table::default();
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let fail = |what: String| Unknown(format!("line {}: {what}", n + 1));
        let (key, def) = line
            .split_once(':')
            .ok_or_else(|| fail("expected KEY: DEFINITION".into()))?;
        let key = key.trim();
        let value = encode_definition(def).map_err(|e| fail(e.0))?;
        let again = if NAME.is_match(key) {
            table.names.insert(key.to_string(), value).is_some()
        } else {
            let index = crate::expr::parse_int(key)
                .and_then(|i| usize::try_from(i).ok())
                .filter(|&i| i < ENTRIES)
                .ok_or_else(|| {
                    fail(format!(
                        "'{key}' is neither a name nor an index below 0x100"
                    ))
                })?;
            table.indices.insert(index, value).is_some()
        };
        if again {
            return Err(fail(format!("a second definition for {key}")));
        }
    }
    Ok(table)
}

/// The two access hints of a reference line to this definition: for each
/// of `*ma1` and `*ma2`, 1 read (or unused), 2 written, 3 both.  A long
/// `*ma1` gives `*ma2` the same hint.
pub fn access(value: u128, long: &BTreeSet<u8>) -> Result<(u8, u8), Unknown> {
    let (text, long) = slots(value, long)?;
    let hint = |n: u8| {
        let name = format!("ma{n}");
        let (mut read, mut written) = (false, false);
        for t in &text {
            let mut parts: Vec<&str> = t.split(" = ").collect();
            let expr = parts.pop().unwrap_or("");
            written |= parts.iter().any(|d| d.contains(&name));
            read |= expr.contains(&name);
        }
        2 * u8::from(written) + u8::from(read || !written)
    };
    let first = hint(1);
    Ok((first, if long.contains(&1) { first } else { hint(2) }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn none() -> BTreeSet<u8> {
        BTreeSet::new()
    }

    #[test]
    fn fields_at_documented_bits() {
        // MAC1 opcode in bits 95..91, ALU1 opcode in 72..67, MOV1 in 51..49,
        // ALU2 destination in 7..3, and MOV2 in 2..0.
        let value = 0x18u128 << 91 | 0x20 << 67 | 5 << 49 | 0x15 << 3 | 4;
        let f = Fields::split(value);
        assert_eq!(
            (f.mac1.op, f.alu1.op, f.mov1, f.alu2.dest, f.mov2),
            (0x18, 0x20, 5, 0x15, 4)
        );
        assert_eq!(f.join(), value);
    }

    #[test]
    fn example_from_docs() {
        let value = encode_definition("a3 = a3 + *ma1 * *ma2 || a5l = max(a5l, *ma1)").unwrap();
        let f = Fields::split(value);
        assert_eq!(
            f.mac1,
            Mac {
                op: 0x18,
                s1: 8,
                s2: 9,
                addend: 0x13,
                dest: 0x13
            }
        );
        assert_eq!(
            f.alu1,
            Alu {
                op: 0x1C,
                a: 5,
                b: 0x18,
                dest: 5
            }
        );
        assert_eq!((f.mac2.op, f.alu2.op, f.mov1, f.mov2), (0x0F, 0x1F, 0, 0));
        assert_eq!(
            decode_definition(value, &none()).unwrap(),
            "a3 = a3 + *ma1 * *ma2 || a5l = max(a5l, *ma1)"
        );
    }

    #[test]
    fn unit_selects_implicit_operands() {
        let value =
            encode_definition("nop || nop || a1 = x2 * a0l || btr2 = a0 || ce1 = 1 || ff2 = *ma1")
                .unwrap();
        let f = Fields::split(value);
        assert_eq!(f.mac2.s1, NONE4);
        assert_eq!(f.alu2.dest, 0x1E);
        assert_eq!((f.mov1, f.mov2), (3, 4));
        assert!(encode_definition("a1 = x2 * a0l").is_err());
        assert!(encode_definition("nop || nop || nop || nop || ce2 = 1").is_err());
    }

    #[test]
    fn double_assignment_loads_the_unit_accumulator() {
        let value =
            encode_definition("*ma1 = a0 = a0 + a1l * a2l || nop || *ma2 = a1 = a1 + a1l * a2l")
                .unwrap();
        let f = Fields::split(value);
        assert_eq!((f.mac1.dest, f.mac2.dest), (0x1C, 0x1D));
        assert!(encode_definition("*ma1 = a1 = a0 + a1l * a2l").is_err());
    }

    #[test]
    fn reversed_opcode_keeps_long_memory_out_of_b() {
        let value = encode_definition("nop || a0 = a1 - *(long*)ma1").unwrap();
        let f = Fields::split(value);
        assert_eq!(
            f.alu1,
            Alu {
                op: 0x01,
                a: 0x18,
                b: 0x11,
                dest: 0x10
            }
        );
        let (text, long) = slots(value, &none()).unwrap();
        assert_eq!(text[1], "a0 = a1 - *(long*)ma1");
        assert!(long.contains(&1));
        assert_eq!(header(&text.join(" || ")), "long");
    }

    #[test]
    fn long_operands_from_references() {
        let value = encode_definition("a4 = a4 - *ma1 * *ma3").unwrap();
        let long = BTreeSet::from([1]);
        let text = decode_definition(value, &long).unwrap();
        assert_eq!(text, "a4 = a4 - *(long*)ma1 * *ma3");
        assert_eq!(header(&text), "long, int");
        assert_eq!(encode_definition(&text).unwrap(), value);
    }

    #[test]
    fn access_hints() {
        let value = encode_definition("*ma1 = a4h || a4l = max(a4l, *ma2)").unwrap();
        assert_eq!(access(value, &none()).unwrap(), (2, 1));
    }

    #[test]
    fn table_lines() {
        let text = "# a table\n0x10: a4 = a4 - *ma1 * *ma3\n\n17: nop # none\nfar_2: nop\n";
        let table = parse_table(text).unwrap();
        assert_eq!(
            table.indices.keys().copied().collect::<Vec<_>>(),
            [0x10, 0x11],
            "hex and decimal indices"
        );
        assert_eq!(table.indices[&0x11], encode_definition("nop").unwrap());
        assert_eq!(table.names.keys().collect::<Vec<_>>(), ["far_2"]);
        for bad in [
            "0x10 nop",
            "0x100: nop",
            "Lms: nop",
            "0x10: a9 = 0",
            "a: nop\na: nop",
        ] {
            assert!(parse_table(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn rejects_reserved_bits() {
        assert!(decode_definition(1 << 47, &none()).is_err());
    }
}
