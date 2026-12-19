//! Multiply-accumulate loops: declared functions whose calls compile to a
//! fixed sequence over fixed registers, and the CLIW definitions that the
//! sequences reference.  Each sequence follows from
//! docs/src/content/docs/dev-guide/carmel-semantics.md and
//! docs/src/content/docs/dev-guide/cliw.md.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use crate::mir::Reg;
use anyhow::{Result, bail, ensure};
use carmel::grammar::CliwRef;

/// A CLIW definition that the loops reference, by its name in the table
/// that `--cliw` names (docs/src/content/docs/dev-guide/cliw.md, "Text
/// form").  A loop whose definition the table lacks does not compile.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Def {
    /// One tap of `lms81`.
    Lms,
    /// The load of a pass of `far_copy`.
    FarLoad,
    /// The store of a pass of `far_copy`.
    FarStore,
    /// The clear of a pass of `far_clear`.
    FarClear,
    /// One tap of `peak85`.
    Peak,
}

const DEFS: [Def; 5] = [
    Def::Lms,
    Def::FarLoad,
    Def::FarStore,
    Def::FarClear,
    Def::Peak,
];

/// The indices that the definitions take, in the order of [`DEFS`].
static INDICES: OnceLock<Vec<usize>> = OnceLock::new();

/// The definitions of the table that `--cliw` names, by name.
static TABLE: OnceLock<BTreeMap<String, u128>> = OnceLock::new();

/// The CLIW indices that the download leaves free by default: those that
/// no reference line of the mask ROM runs
/// (docs/src/content/docs/dev-guide/cliw-defs.md, "Runnable lines").
pub const FREE: &str = "0x81-0x85,0x89-0xff";

/// Gives the definitions the first indices of `free`.
pub fn allocate(free: &[usize]) -> Result<()> {
    ensure!(
        free.len() >= DEFS.len(),
        "the loops need {} free CLIW indices",
        DEFS.len()
    );
    let _ = INDICES.set(free[..DEFS.len()].to_vec());
    Ok(())
}

/// Takes the definitions of the loops from the named ones of a table.
pub fn take(names: BTreeMap<String, u128>) -> Result<()> {
    if let Some(name) = names.keys().find(|n| DEFS.iter().all(|d| d.name() != *n)) {
        bail!("no loop references a CLIW definition named {name}");
    }
    let _ = TABLE.set(names);
    Ok(())
}

impl Def {
    pub fn name(self) -> &'static str {
        match self {
            Def::Lms => "lms",
            Def::FarLoad => "far_load",
            Def::FarStore => "far_store",
            Def::FarClear => "far_clear",
            Def::Peak => "peak",
        }
    }

    /// The bits that the table of `--cliw` gives, if any.
    pub fn value(self) -> Option<u128> {
        TABLE.get()?.get(self.name()).copied()
    }

    pub fn index(self) -> usize {
        let default = || {
            let free = crate::cliw_indices(FREE).expect("the default free indices");
            free[..DEFS.len()].to_vec()
        };
        INDICES.get_or_init(default)[self as usize]
    }

    fn at(index: usize) -> Option<Def> {
        DEFS.into_iter().find(|d| d.index() == index)
    }
}

/// A line of a sequence.
pub enum Line {
    /// One program word, as assembly text.
    Word(String),
    /// A label at the next program word.
    Label(String),
}

/// The registers of a sequence's arguments and result, and the registers
/// that the sequence changes.  The arguments are scalars in order; an
/// accumulator in memory is a pointer to an `i64`, which holds the 40-bit
/// value sign-extended.
pub struct Kernel {
    pub args: &'static [Reg],
    pub rets: &'static [Reg],
    pub clobbers: &'static [Reg],
    /// A declared function whose call follows the sequence's call in its
    /// block and takes more results, from these registers.
    pub more: Option<(&'static str, &'static [Reg])>,
    body: fn(&str) -> Vec<String>,
}

impl Kernel {
    /// The CLIW definitions that the sequence references.
    pub fn defs(&self) -> BTreeSet<Def> {
        (self.body)("")
            .iter()
            .filter_map(|l| l.strip_prefix(".insn 0x"))
            .filter_map(|v| CliwRef::decode(u64::from_str_radix(v, 16).ok()?))
            .filter_map(|r| Def::at(r.index))
            .collect()
    }

    /// Whether the sequence runs straight through, without a loop or a
    /// label.
    pub fn plain(&self) -> bool {
        (self.body)("")
            .iter()
            .all(|l| !l.ends_with(':') && !l.starts_with("repeat") && !l.starts_with("bkrep"))
    }

    /// The lines, with `end` as the name of a label of the sequence.
    pub fn lines(&self, end: &str) -> Vec<Line> {
        (self.body)(end)
            .into_iter()
            .map(|l| match l.strip_suffix(':') {
                Some(label) => Line::Label(label.to_string()),
                None => Line::Word(l),
            })
            .collect()
    }
}

use Reg::{A, Ah, Al, R};

const R0: Reg = R(0);
const R1: Reg = R(1);
const R3: Reg = R(3);
const R4: Reg = R(4);
const R5: Reg = R(5);

/// The loop of a name, if the name is one.
pub fn kernel(name: &str) -> Option<Kernel> {
    let k = |args, clobbers, body| {
        Some(Kernel {
            args,
            rets: &[],
            clobbers,
            more: None,
            body,
        })
    };
    // An operation on registers, which changes the accumulator of its
    // result.
    let op = |args, rets, clobbers, body| {
        Some(Kernel {
            args,
            rets,
            clobbers,
            more: None,
            body,
        })
    };
    match name {
        "__carmel_lms81" => op(
            &[R0, R1, R3, R4, R5, Al(2), Ah(2), Ah(1)],
            &[Al(1)],
            &[A(0), A(1), A(2), R1, R3, R4, R5],
            lms81,
        ),
        "__carmel_dot2" => k(&[R0, R4, R5, R1], &[A(0), A(1), A(2), R1, R4, R5], |_| {
            dot2(false)
        }),
        "__carmel_dot2_ring" => k(
            &[R0, R4, R5, R1, Al(2), Ah(2)],
            &[A(0), A(1), A(2), R1, R4, R5],
            |_| dot2(true),
        ),
        "__carmel_lms_shift" => k(
            &[Al(0), R1, R3, R5, Ah(1), Al(2)],
            &[A(0), R1, R3, R4, R5],
            lms_shift,
        ),
        "__carmel_dot2_round" => op(&[R4, R5, R1], &[Ah(0)], &[A(0), A(1), R1, R4, R5], |_| {
            dot2_round(false)
        }),
        "__carmel_dot2_ring_round" => op(
            &[R4, R5, R1, Al(2), Ah(2)],
            &[Ah(0)],
            &[A(0), A(1), R1, R4, R5],
            |_| dot2_round(true),
        ),
        "__carmel_lms81_2_round" => op(
            &[R1, R3, R4, R5, Al(2), Ah(2), Ah(1), Al(3), Ah(3)],
            &[A(0)],
            &[A(0), A(1), A(2), A(3), R1, R3, R4, R5],
            |_| lms81_2_round(),
        )
        .map(|k| Kernel {
            more: Some(("__carmel_lms81_2_ends", &[A(3)])),
            ..k
        }),
        "__carmel_dot2_ring2_round" => op(
            &[R4, R5, R1, Al(2), Ah(2), R3, R0],
            &[Ah(0)],
            &[A(0), A(1), R0, R1, R3, R4, R5],
            |_| dot2_ring2_round(),
        ),
        "__carmel_poly2" => k(
            &[R0, R4, R5, R1, Al(2), Ah(2)],
            &[A(0), A(1), A(2), R1, R4, R5],
            |_| poly2(),
        ),
        "__carmel_poly2_round" => op(
            &[R4, R5, R1, Al(2), Ah(2)],
            &[A(0)],
            &[A(0), A(1), R1, R4, R5],
            |_| poly2_round(),
        ),
        "__carmel_far_copy_up" => k(FAR_COPY, COPY_CLOBBERS, |end| far(end, true, false)),
        "__carmel_far_copy_down" => k(FAR_COPY, COPY_CLOBBERS, |end| far(end, true, true)),
        "__carmel_far_clear_up" => k(FAR_CLEAR, CLEAR_CLOBBERS, |end| far(end, false, false)),
        "__carmel_far_clear_down" => k(FAR_CLEAR, CLEAR_CLOBBERS, |end| far(end, false, true)),
        "__carmel_peak85" => op(
            &[R4, R3, Al(1), Ah(1), Ah(2), R1, Ah(0)],
            &[Al(0)],
            &[A(0), A(1), A(3), A(4), A(5), R3, R4],
            peak85,
        ),
        _ => None,
    }
}

/// An operation that compiles to one instruction over allocated
/// registers: the mnemonic, and the `ecfg` that the instruction needs.
/// The operands are the call's arguments in order; `macr` adds the product
/// of the second and third to the first and gives the result's high word.
pub fn scalar(name: &str) -> Option<(&'static str, Option<u8>)> {
    Some(match name {
        // semantics.md, "Exponent": the shifts that normalize a 32-bit
        // value, 0 for 0.
        "__carmel_exp32" => ("exp", None),
        // `exp` of the 40-bit sum of three 32-bit values.
        "__carmel_exp_sum3" => ("exp", None),
        // `macr` with `ecfg` 5: the doubled product added, the sum
        // saturated to 32 bits, and rounded ("Modes", "Multiplies").
        "__carmel_macr_sat" => ("macr", Some(5)),
        // `add`, `sub`, and `abs` with `ecfg` 4 saturate to the
        // destination's width ("Modes"), and `shifta` saturates a left
        // shift to 32 bits ("Shifts").
        "__carmel_shift_sat32" => ("shifta", Some(4)),
        "__carmel_add_sat32" | "__carmel_add_sat16" => ("add", Some(4)),
        "__carmel_sub_sat32" | "__carmel_sub_sat16" => ("sub", Some(4)),
        "__carmel_abs_sat16" => ("abs", Some(4)),
        _ => return None,
    })
}

const FAR_COPY: &[Reg] = &[R0, Ah(0), R3, R4, R5, Al(1), Ah(1), Al(2)];
const FAR_CLEAR: &[Reg] = &[R0, Ah(0), R4, R5, Al(1), Ah(1), Al(2)];
const COPY_CLOBBERS: &[Reg] = &[A(0), A(1), A(3), A(4), A(5), R3, R4, R5];
const CLEAR_CLOBBERS: &[Reg] = &[A(0), A(1), A(3), A(4), A(5), R4, R5];

/// A reference line to `def`, with the access hints of the definition's
/// reads and writes of `*ma1` and `*ma2`.  Pointer modes: 2 `rN++`, 3
/// `rN--`, 6 no pointer, 7 `(long*)` for the next pointer; the register
/// counts within the bank that the selector gives the pointer
/// (docs/src/content/docs/dev-guide/cliw.md, "What the reference line adds").
fn reference(def: Def, select: u8, pointers: [(u8, u8); 4]) -> String {
    let mut r = CliwRef {
        index: def.index(),
        select,
        pointers,
        access: (0, 0),
        flags: 0,
    };
    // Without the definition, the compiler stops before it emits the line.
    if let Some(value) = def.value() {
        let long = r.long_slots().collect();
        r.access = carmel::cliw::access(value, &long).expect("a definition of the loops");
    }
    format!(".insn 0x{:012x}", r.encode())
}

/// Selector 12 takes pointers 1 and 2 from r4..r7.
fn ref_peak() -> String {
    // (r3++, r4)
    reference(Def::Peak, 12, [(2, 3), (0, 0), (6, 0), (6, 0)])
}

/// Selector 12 takes pointers 1 and 2 from r4..r7.
fn ref_lms() -> String {
    // (r3++, r4++, r5++)
    reference(Def::Lms, 12, [(2, 3), (2, 0), (2, 1), (6, 0)])
}

/// Selector 13 takes pointers 2 and 3 from r4..r7.
fn ref_far_load(down: bool) -> String {
    // ((long*)r3++, r5++, r5++), or r3--
    let step = if down { 3 } else { 2 };
    reference(Def::FarLoad, 13, [(7, 3), (step, 3), (2, 1), (2, 1)])
}

/// Selector 14 takes pointers 0 and 1 from r4..r7.
fn ref_far_store(def: Def, down: bool) -> String {
    // ((long*)r4++), or r4--
    let step = if down { 3 } else { 2 };
    reference(def, 14, [(7, 0), (step, 0), (6, 0), (6, 0)])
}

fn words(lines: &[&str]) -> Vec<String> {
    lines.iter().map(|l| l.to_string()).collect()
}

/// `rl4` and `rm4` from the low and high halves of `acc`, and `r5` in
/// `spec` mode.  An update of `r5` comes two words or more later, as in
/// the tests of the `modulo` suite.
fn ring(acc: u8) -> Vec<String> {
    vec![
        format!("move rl4,a{acc}l || nop"),
        format!("move rm4,a{acc}h || nop"),
        // `pacfg` holds two bits per pointer register: r5's are 11..10.
        "move pacfg,0xc00".to_string(),
    ]
}

/// `repeat r4`, after the ring's words, which give `r4` the distance that
/// a register count needs, with `ecfg` 1 and `first` in the words that it
/// runs once (semantics.md, "Loops").
fn once(first: &str) -> Vec<String> {
    words(&["repeat r4 || nop", "move ecfg,1", first, "nop || nop"])
}

/// Accumulator `n` from the `i64` at `r0 + 4 * k`: the low 32 bits, then
/// the guard byte from bits 39..32 through the low half of `t`.
fn load(n: u8, k: i32, t: u8) -> Vec<String> {
    let at = |w: i32| match 4 * k + w {
        0 => "*r0".to_string(),
        o => format!("*(r0+{o})"),
    };
    vec![
        format!("move.48 a{n}l,{}", at(0)),
        format!("move.48 a{n}h,{}", at(1)),
        format!("move.48 a{t}l,{}", at(2)),
        format!("move.48 gb{n},a{t}l"),
    ]
}

/// Accumulator `n` to the `i64` at `r0 + 4 * k`, sign-extended from 40
/// bits: the shift right by 32 into `t` gives the guard byte
/// sign-extended in the low word and the sign in the high word.
fn store(n: u8, k: i32, t: u8) -> Vec<String> {
    let at = |w: i32| match 4 * k + w {
        0 => "*r0".to_string(),
        o => format!("*(r0+{o})"),
    };
    vec![
        format!("move.48 {},a{n}l", at(0)),
        format!("move.48 {},a{n}h", at(1)),
        format!("shifta a{t},a{n},-32 || nop"),
        format!("move.48 {},a{t}l", at(2)),
        format!("move.48 {},a{t}h", at(3)),
    ]
}

/// `__carmel_lms81(acc, n, taps, out, x, first, last, mu)`:
/// [`Def::Lms`] repeated `n` times after the words that give the first reference
/// what the reference before would have left.  The result is `est`.
fn lms81(_: &str) -> Vec<String> {
    let mut v = ring(2);
    v.push("move ecfg,1".into());
    // `l1` tells whether a tap's update was limited (cliw.md, "Chip
    // behavior"); only a write to `est` clears `l`.
    v.push("move est,0".into());
    v.extend(load(0, 0, 2));
    v.extend(words(&[
        "repeat r1 || nop",
        // The three words that run once: the sample for the first tap's
        // product, the first tap's update, and the sample of that update.
        "move a1l,*r5++ || nop",
        "macr a2,*r5,a1h,*r3++",
        "move ff1,*r5++ || nop",
    ]));
    v.push(ref_lms());
    // `est` reads the flags two words after their last write.
    v.extend(words(&["move pacfg,0", "move ecfg,0", "move.48 a1l,est"]));
    v.extend(store(0, 0, 2));
    v
}

/// `__carmel_lms81_2_round(n1, taps, out, x1, first, last, mu, x2, n2)`:
/// [`lms81`] over two windows of one ring with one sum, which starts at
/// the rounding constant.  The second window's taps and outputs follow the
/// first's: `r4` is there, and `r3` one word past, since the first window
/// reads one tap more than it updates.  The result's high word is the
/// sum's high word, rounded and limited to 32 bits, and the low word
/// `est`, whose `l1` tells whether an update of either window left 32
/// bits.  A second count of 0 reads the window's first words and writes
/// nothing.  The results of `__carmel_lms81_2_ends` are the samples
/// behind the windows, which the definition passes through `a1l`: the
/// first window's in the low word, the second's in the high word.
fn lms81_2_round() -> Vec<String> {
    let mut v = ring(2);
    v.extend(words(&[
        "move ecfg,1",
        "move est,0",
        "clracc clrr,nomodify,nomodify,nomodify,nomodify,nomodify || nop",
    ]));
    let window = || {
        words(&[
            "move a1l,*r5++ || nop",
            "macr a2,*r5,a1h,*r3++",
            "move ff1,*r5++ || nop",
        ])
    };
    v.push("repeat r1 || nop".into());
    v.extend(window());
    v.push(ref_lms());
    // The pointers come two instructions before their first use.
    v.extend(words(&[
        "changer r3,r3-1 || nop",
        "move r5,a3l || nop",
        "move a3l,a1l || nop",
        "repeat a3h || nop",
    ]));
    v.extend(window());
    v.push(ref_lms());
    // `est` reads the flags two words after their last write.
    v.extend(words(&[
        "move pacfg,0",
        "move ecfg,0",
        "move a3h,a1l || nop",
        "move.48 a1l,est",
        "lim a0,a0 || nop",
        "move a0l,a1l || nop",
    ]));
    v
}

/// `__carmel_peak85(taps, x, first, last, step, lead, pairs)`: `lead`
/// taps updated by `round(tap + x * step)`, then `pairs` passes of a block
/// loop with [`Def::Peak`], which updates one tap a pass and sums the
/// squares of the two updates before; `maxm` keeps the largest sum and
/// the tap's address in `minmax`, which starts at 0.  The four words that
/// run once before the block update two taps and square the first, so
/// that the first pass finds what a pass before would have left.  The
/// result is `minmax` after the sum of the last two taps.
fn peak85(end: &str) -> Vec<String> {
    let mut v = words(&[
        "move rl2,a1l || nop",
        "move rm2,a1h || nop",
        "move a4,0 || nop",
        "move a3,0 || nop",
        "move ecfg,5",
        // `r3` in `spec` mode: bits 7..6.
        "move pacfg,0xc0",
        // `minmax` takes the half two words after its load (semantics.md,
        // "Min and max").
        "move.48 minmax,a4l",
        "repeat r1 || nop",
        "nop || nop",
        "nop || nop",
        "nop || nop",
        "macr *r4++,*r3++,a2h",
    ]);
    v.push(format!("bkrep a0h,{end},#4 || nop"));
    v.extend(words(&[
        "macr a0,*r3++,a2h,*r4",
        "move *r4++,a0h || mpyss a1,a0h,a0h",
        "macr a0,*r3++,a2h,*r4",
        "move *r4++,a0h || nop",
    ]));
    v.push(ref_peak());
    v.push("maxm a4,a5,r4 || move *r4++,a0h".into());
    v.push(format!("{end}:"));
    v.extend(words(&[
        "macss a1,a0h,a0h || nop",
        "maxm a4,a1,r4 || nop",
        "move pacfg,0",
        "move ecfg,0",
        "move a0l,minmax || nop",
    ]));
    v
}

/// `__carmel_dot2(acc, n, x, h)` and `__carmel_dot2_ring(acc, n, x, h,
/// first, last)`: `n` pairs of products, the even words into `a0` and the
/// odd ones into `a1`.
fn dot2(ring_x: bool) -> Vec<String> {
    let mut v = if ring_x { ring(2) } else { Vec::new() };
    v.push("move ecfg,1".into());
    v.push("move a1,0 || nop".into());
    v.extend(load(0, 0, 2));
    v.extend(words(&[
        "repeat r4 || nop",
        "nop || nop",
        "nop || nop",
        "nop || nop",
        "macss a0,*r5++,*r1++ || macss a1,*r5++,*r1++",
        "add a0,a0,a1 || nop",
    ]));
    if ring_x {
        v.push("move pacfg,0".into());
    }
    v.push("move ecfg,0".into());
    v.extend(store(0, 0, 1));
    v
}

/// `__carmel_lms_shift(n, n, taps, x, mu, new)`: a block loop of two words
/// that updates each tap by `macr` with `ecfg` 5, the tap from memory as
/// the addend, lined up with bit 16 ("Modes"; cliw.md, "Addend from
/// memory"), then a repeated move that shifts the samples up by one word
/// from the top, and `new` into the first word.  `bkrep` runs four words
/// once, so that the block's last word is the sixth after `bkrep`, and
/// the count comes two words or more after its load ("Loops").
fn lms_shift(end: &str) -> Vec<String> {
    let mut v = words(&["move ecfg,5", "nop || nop"]);
    v.push(format!("bkrep a0l,{end},#4 || nop"));
    v.extend(words(&[
        "nop || nop",
        "nop || nop",
        "nop || nop",
        "nop || nop",
        "macr a0,*r5++,a1h,*r3",
        "move *r3++,a0h || nop",
    ]));
    v.push(format!("{end}:"));
    v.extend(words(&[
        "changer r4,r5 || nop",
        "changer r5,r5-1 || nop",
        "repeat r1 || nop",
        "move ecfg,0",
        "nop || nop",
        "nop || nop",
        "move *r4--,*r5-- || nop",
        "move *r4,a2l || nop",
    ]));
    v
}

/// `__carmel_dot2_round(n, x, h)` and `__carmel_dot2_ring_round(n, x, h,
/// first, last)`: as [`dot2`] from 0, with `a0` from `clrr`, the rounding
/// constant ("Accumulators"), and the sum limited to 32 bits by `lim`.
fn dot2_round(ring_x: bool) -> Vec<String> {
    let mut v = if ring_x {
        let mut v = ring(2);
        v.extend(once(
            "clracc clrr,clr,nomodify,nomodify,nomodify,nomodify || nop",
        ));
        v
    } else {
        words(&[
            "move ecfg,1",
            "clracc clrr,clr,nomodify,nomodify,nomodify,nomodify || nop",
            "repeat r4 || nop",
            "nop || nop",
            "nop || nop",
            "nop || nop",
        ])
    };
    v.extend(words(&[
        "macss a0,*r5++,*r1++ || macss a1,*r5++,*r1++",
        "add a0,a0,a1 || nop",
        "lim a0,a0 || nop",
    ]));
    if ring_x {
        v.push("move pacfg,0".into());
    }
    v.push("move ecfg,0".into());
    v
}

/// `__carmel_dot2_ring2_round(n1, x1, h, first, last, n2, x2)`: [`dot2_round`]
/// over two windows of one ring, `n1` pairs from `x1` and then `n2` pairs
/// from `x2`, with the taps from `h` on for both; `r1` steps on from the
/// first window's taps to the second's.
fn dot2_ring2_round() -> Vec<String> {
    let mut v = ring(2);
    v.extend(once(
        "clracc clrr,clr,nomodify,nomodify,nomodify,nomodify || nop",
    ));
    v.extend(words(&[
        "macss a0,*r5++,*r1++ || macss a1,*r5++,*r1++",
        "changer r5,r0 || nop",
        "repeat r3 || nop",
        "nop || nop",
        "nop || nop",
        "nop || nop",
        "macss a0,*r5++,*r1++ || macss a1,*r5++,*r1++",
        "add a0,a0,a1 || nop",
        "lim a0,a0 || nop",
        "move pacfg,0",
        "move ecfg,0",
    ]));
    v
}

/// `__carmel_poly2(acc, n, x, c, first, last)`: each sample times two
/// coefficients, into `a0` and `a1`.  The even half reads `*r5` and the
/// odd half `*r5++`, the same word, since the pointer unit runs the halves
/// in order.
fn poly2() -> Vec<String> {
    let mut v = ring(2);
    v.push("move ecfg,1".into());
    v.extend(load(0, 0, 2));
    v.extend(load(1, 1, 2));
    v.extend(words(&[
        "repeat r4 || nop",
        "nop || nop",
        "nop || nop",
        "nop || nop",
        "macss a0,*r5,*r1++ || macss a1,*r5++,*r1++",
        "move pacfg,0",
        "move ecfg,0",
    ]));
    v.extend(store(0, 0, 2));
    v.extend(store(1, 1, 2));
    v
}

/// `__carmel_poly2_round(n, x, c, first, last)`: [`poly2`] with both
/// accumulators from `clrr`, the rounding constant, and limited to 32 bits
/// by `lim`.  The result's high word is the first filter's high word, and
/// the low word the second's.
fn poly2_round() -> Vec<String> {
    let mut v = ring(2);
    v.extend(once(
        "clracc clrr,clrr,nomodify,nomodify,nomodify,nomodify || nop",
    ));
    v.extend(words(&[
        "macss a0,*r5,*r1++ || macss a1,*r5++,*r1++",
        "lim a0,a0 || lim a1,a1",
        "move pacfg,0",
        "move ecfg,0",
        "move a0l,a1h || nop",
    ]));
    v
}

/// `__carmel_far_copy_*(acc, n, src, dst, x, first, last, scale)` and
/// `__carmel_far_clear_*(acc, n, dst, x, first, last, scale)`: `n` passes
/// of a block loop of two words, `n` at least 1.  The energies go to `a3`
/// and `a4`; `a5` carries the long word from [`Def::FarLoad`] to
/// [`Def::FarStore`].  The four
/// words that run once before the block give the block the distance from
/// `bkrep` that semantics.md, "Loops", asks for.
fn far(end: &str, copy: bool, down: bool) -> Vec<String> {
    let mut v = ring(1);
    v.push("move ecfg,1".into());
    v.push("move a4,0 || nop".into());
    v.push(format!("bkrep a0h,{end},#4 || nop"));
    v.extend(load(3, 0, 5));
    if copy {
        v.push(ref_far_load(down));
        v.push(ref_far_store(Def::FarStore, down));
    } else {
        v.push("mpyss a1h,*r5++,a2l || mpyss a0h,*r5++,a2l".into());
        v.push(ref_far_store(Def::FarClear, down));
    }
    v.push(format!("{end}:"));
    v.extend(words(&[
        "add a3,a3,a4 || nop",
        "move pacfg,0",
        "move ecfg,0",
    ]));
    v.extend(store(3, 0, 4));
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A reference line names its definition's index, the pointers that it
    /// is built from, and the hints of the definition's reads and writes.
    #[test]
    fn references() {
        let table = carmel::cliw::parse_table(include_str!("../../firmware/cliw.txt")).unwrap();
        take(table.names).unwrap();
        let line = |s: String| {
            let v = u64::from_str_radix(s.trim_start_matches(".insn 0x"), 16).unwrap();
            CliwRef::decode(v).unwrap()
        };
        let lms = line(ref_lms());
        assert_eq!((lms.index, lms.access), (Def::Lms.index(), (1, 2)));
        let text = format!("cliwexe {:#x}(r3++, r4++, r5++)", Def::Lms.index());
        assert_eq!(lms.text().unwrap(), text);
        let clear = line(ref_far_store(Def::FarClear, true));
        assert_eq!((clear.index, clear.access), (Def::FarClear.index(), (2, 2)));
        let text = format!("cliwexe {:#x}((long*)r4--)", Def::FarClear.index());
        assert_eq!(clear.text().unwrap(), text);
    }
}
