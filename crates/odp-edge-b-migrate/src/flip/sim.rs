//! A model of stock U-Boot running the flip's scripts, for tests and for
//! the traces of the flip's NAND operations: the hush commands the
//! scripts use, over mtd0's raw pages.
//!
//! `nand read` and `nand read.raw` read as stock U-Boot's driver does.  A
//! page whose dirty marker is `0x00` goes through BCH, and fails past
//! correction.  A page whose dirty marker is `0xff`, or another value with
//! at most 4 zero bits in the first sector's ECC bytes, is blank: with at
//! most 4 zero bits in its data and its first 4 out-of-band bytes, the
//! page and its out-of-band bytes read as `0xff`, and with more, the read
//! fails.  Any other page goes through BCH.  `nand read.raw` also gives
//! the out-of-band bytes, and `nand read.oob` gives them as stored.  `nand
//! write` programs only pages that hold a byte other than `0xff`.  `nand
//! read` and `nand write` skip blocks marked bad.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use crc::{CRC_32_ISO_HDLC, Crc};
use odp_edge_b_boot::layout::{BLOCK, PAGE, Placement, SCAN_STEP};
use odp_edge_b_boot::mtd0;
use odp_edge_b_boot::scan::{OOB, Op, PAGES_PER_BLOCK, Page, Pages, RAW, Snapshot, Status};

use super::{Filler, H0_FILE, LOADER_FILE, Staged};

/// Page 32's dirty marker as [`Faults::short_erases`] leave the page.
const MARKER: u8 = 0xfe;

/// Stock U-Boot's default `bootcmd`, and the stock variables it runs.
pub const STOCK_ENV: [(&str, &str); 3] = [
    ("bootcmd", "run chk_parts; run linux_boot"),
    ("chk_parts", "mtdparts default"),
    (
        "linux_boot",
        "run chk_parts; ubi part rootfs && ubifsmount ubi0:rootfs && bootm",
    ),
];

const MEM_AT: u32 = 0xcc00_0000;
const MEM_LEN: usize = 0x40_0000;

/// How a script ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ended {
    Reset,
    /// Stock Linux boots.
    Linux,
    /// `bootcmd` ran out, and stock U-Boot waits at its prompt, off the
    /// network until a power cycle.
    Prompt,
}

/// Faults of the NAND.
#[derive(Clone, Debug, Default)]
pub struct Faults {
    /// Pages whose `nand read` fails although they hold what the writes
    /// left.
    pub failing_reads: BTreeSet<u32>,
    /// Pages that the next erases of their block, this many, leave as they
    /// were.
    pub stuck_erases: BTreeMap<u32, usize>,
    /// Block 0's erases, counted from 1, that leave page 32 with the dirty
    /// marker [`MARKER`] and every other byte erased, and still report
    /// success, as stock's erase does after a failure.
    pub short_erases: BTreeSet<usize>,
    /// Every `saveenv` fails, and leaves the saved environment as it was.
    pub saveenv_fails: bool,
}

/// Stock U-Boot at a boot: mtd0, the environment, and stock's root file
/// system.
pub struct Machine {
    pub flash: Snapshot,
    pub env: HashMap<String, String>,
    /// The environment the last `saveenv` saved.
    pub saved: Option<HashMap<String, String>>,
    /// By path from the file system's root, such as `boot/odp-h0.bin`.
    pub files: HashMap<String, Vec<u8>>,
    pub faults: Faults,
    /// Each erase and page program, in order.
    pub ops: Vec<Op>,
    block0_erases: usize,
    /// Whether `ubi part` attached UBI at this boot: stock fails a second.
    ubi: bool,
    mem: Vec<u8>,
}

#[derive(Debug)]
enum Node {
    Cmd(Vec<String>),
    /// Runs on while each succeeds.
    And(Vec<Node>),
    List(Vec<Node>),
    For(String, Vec<String>, Box<Node>),
    If(Box<Node>, Box<Node>, Option<Box<Node>>),
}

struct Parser {
    tokens: Vec<String>,
    at: usize,
}

impl Parser {
    fn new(text: &str) -> Parser {
        let mut tokens = Vec::new();
        for word in text.split_whitespace() {
            let mut rest = word;
            while let Some(i) = rest.find(';') {
                if i > 0 {
                    tokens.push(rest[..i].to_owned());
                }
                tokens.push(";".into());
                rest = &rest[i + 1..];
            }
            if !rest.is_empty() {
                tokens.push(rest.to_owned());
            }
        }
        Parser { tokens, at: 0 }
    }

    fn peek(&self) -> Option<&str> {
        self.tokens.get(self.at).map(String::as_str)
    }

    fn next(&mut self) -> String {
        let t = self.tokens.get(self.at).cloned();
        self.at += 1;
        t.expect("a complete script")
    }

    fn expect(&mut self, word: &str) {
        let t = self.next();
        assert_eq!(t, word, "a script with {word} at token {}", self.at);
    }

    fn list(&mut self, stops: &[&str]) -> Node {
        let mut items = Vec::new();
        loop {
            while self.peek() == Some(";") {
                self.at += 1;
            }
            match self.peek() {
                None => break,
                Some(t) if stops.contains(&t) => break,
                Some(_) => items.push(self.and()),
            }
        }
        Node::List(items)
    }

    fn and(&mut self) -> Node {
        let mut parts = vec![self.item()];
        while self.peek() == Some("&&") {
            self.at += 1;
            parts.push(self.item());
        }
        Node::And(parts)
    }

    fn item(&mut self) -> Node {
        match self.peek() {
            Some("for") => {
                self.at += 1;
                let var = self.next();
                self.expect("in");
                let mut words = Vec::new();
                while self.peek() != Some(";") {
                    words.push(self.next());
                }
                self.expect(";");
                self.expect("do");
                let body = self.list(&["done"]);
                self.expect("done");
                Node::For(var, words, Box::new(body))
            }
            Some("if") => {
                self.at += 1;
                let cond = self.list(&["then"]);
                self.expect("then");
                let then = self.list(&["else", "fi"]);
                let otherwise = (self.peek() == Some("else")).then(|| {
                    self.at += 1;
                    Box::new(self.list(&["fi"]))
                });
                self.expect("fi");
                Node::If(Box::new(cond), Box::new(then), otherwise)
            }
            _ => {
                let mut words = Vec::new();
                while !matches!(self.peek(), None | Some(";") | Some("&&")) {
                    words.push(self.next());
                }
                Node::Cmd(words)
            }
        }
    }
}

fn parse(text: &str) -> Node {
    let mut p = Parser::new(text);
    let node = p.list(&[]);
    assert!(p.peek().is_none(), "a script with {:?} left", p.peek());
    node
}

fn number(word: &str) -> u64 {
    let digits = word.trim_start_matches("0x");
    u64::from_str_radix(digits, 16).unwrap_or_else(|_| panic!("{word} is no number"))
}

type Res = Result<bool, Ended>;

impl Machine {
    /// Stock U-Boot over `flash`, with stock's variables.
    pub fn new(flash: Snapshot) -> Machine {
        Machine {
            flash,
            env: STOCK_ENV
                .iter()
                .map(|(k, v)| ((*k).into(), (*v).into()))
                .collect(),
            saved: None,
            files: HashMap::new(),
            faults: Faults::default(),
            ops: Vec::new(),
            block0_erases: 0,
            ubi: false,
            mem: vec![0; MEM_LEN],
        }
    }

    /// Runs `bootcmd`.
    pub fn boot(&mut self) -> Ended {
        let bootcmd = self.env["bootcmd"].clone();
        match self.exec(&parse(&bootcmd)) {
            Ok(_) => Ended::Prompt,
            Err(ended) => ended,
        }
    }

    fn mem(&mut self, at: u64, len: u64) -> &mut [u8] {
        let start = (at - u64::from(MEM_AT)) as usize;
        &mut self.mem[start..start + len as usize]
    }

    fn exec(&mut self, node: &Node) -> Res {
        match node {
            Node::List(items) => {
                let mut ok = true;
                for item in items {
                    ok = self.exec(item)?;
                }
                Ok(ok)
            }
            Node::And(parts) => {
                for part in parts {
                    if !self.exec(part)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            Node::For(var, words, body) => {
                let mut ok = true;
                for word in words {
                    let word = self.expand(word);
                    self.env.insert(var.clone(), word);
                    ok = self.exec(body)?;
                }
                Ok(ok)
            }
            Node::If(cond, then, otherwise) => {
                if self.exec(cond)? {
                    self.exec(then)
                } else {
                    otherwise.as_ref().map_or(Ok(true), |o| self.exec(o))
                }
            }
            Node::Cmd(words) => {
                let words: Vec<String> = words.iter().map(|w| self.expand(w)).collect();
                self.command(&words)
            }
        }
    }

    fn expand(&self, word: &str) -> String {
        match word.strip_prefix('$') {
            Some(name) => self.env.get(name).cloned().unwrap_or_default(),
            None => word.into(),
        }
    }

    fn command(&mut self, w: &[String]) -> Res {
        let w: Vec<&str> = w.iter().map(String::as_str).collect();
        match w[..] {
            ["run", ref vars @ ..] => {
                let mut ok = true;
                for var in vars {
                    let Some(text) = self.env.get(*var).cloned() else {
                        return Ok(false);
                    };
                    ok = self.exec(&parse(&text))?;
                }
                Ok(ok)
            }
            ["setenv", name] => {
                self.env.remove(name);
                Ok(true)
            }
            ["setenv", name, ref value @ ..] => {
                self.env.insert(name.into(), value.join(" "));
                Ok(true)
            }
            ["env", "default", ref names @ ..] => {
                for name in names {
                    if let Some((_, v)) = STOCK_ENV.iter().find(|(k, _)| k == name) {
                        self.env.insert((*name).into(), (*v).into());
                    }
                }
                Ok(true)
            }
            ["saveenv"] if self.faults.saveenv_fails => Ok(false),
            ["saveenv"] => {
                self.saved = Some(self.env.clone());
                Ok(true)
            }
            ["ubi", "part", _] => Ok(!std::mem::replace(&mut self.ubi, true)),
            ["mtdparts", ..] | ["ubifsmount", _] => Ok(true),
            ["ubifsload", at, path] => match self.files.get(path).cloned() {
                Some(data) => {
                    self.mem(number(at), data.len() as u64)
                        .copy_from_slice(&data);
                    Ok(true)
                }
                None => Ok(false),
            },
            ["crc32", at, len, to] => {
                let data = self.mem(number(at), number(len)).to_vec();
                let crc = Crc::<u32>::new(&CRC_32_ISO_HDLC).checksum(&data);
                self.mem(number(to), 4).copy_from_slice(&crc.to_le_bytes());
                Ok(true)
            }
            [itest, a, op, b] if itest.starts_with("itest") => {
                let width = if itest.ends_with(".b") { 1 } else { 4 };
                let mut value = |word: &str| match word.strip_prefix('*') {
                    Some(at) => {
                        let bytes = self.mem(number(at), width);
                        bytes.iter().rev().fold(0u64, |v, &b| v << 8 | u64::from(b))
                    }
                    None => number(word),
                };
                let (a, b) = (value(a), value(b));
                Ok(match op {
                    "==" => a == b,
                    "!=" => a != b,
                    _ => panic!("itest with {op}"),
                })
            }
            ["cmp.b", a, b, len] => {
                let x = self.mem(number(a), number(len)).to_vec();
                Ok(x == self.mem(number(b), number(len)))
            }
            ["mw.b", at, value, len] => {
                let value = number(value) as u8;
                self.mem(number(at), number(len)).fill(value);
                Ok(true)
            }
            ["nand", ref args @ ..] => Ok(self.nand(args)),
            ["reset"] => Err(Ended::Reset),
            ["bootm"] => Err(Ended::Linux),
            _ => panic!("stock U-Boot's hush subset for the flip has no {w:?}"),
        }
    }

    fn is_bad(&self, block: u32) -> bool {
        self.flash
            .page(block * PAGES_PER_BLOCK)
            .is_some_and(|p| p.bad_mark())
    }

    /// The pages of `len` bytes from the good block at `offset` on,
    /// skipping blocks marked bad.
    fn good_pages(&self, offset: u64, len: u64) -> Vec<u32> {
        assert!(
            offset.is_multiple_of(u64::from(PAGE)) && len.is_multiple_of(u64::from(PAGE)),
            "nand reads and writes whole pages"
        );
        let mut page = (offset / u64::from(PAGE)) as u32;
        let mut pages = Vec::new();
        while pages.len() < (len / u64::from(PAGE)) as usize {
            if page.is_multiple_of(PAGES_PER_BLOCK) && self.is_bad(page / PAGES_PER_BLOCK) {
                page += PAGES_PER_BLOCK;
                continue;
            }
            pages.push(page);
            page += 1;
        }
        pages
    }

    fn nand(&mut self, args: &[&str]) -> bool {
        let page_len = u64::from(PAGE);
        match *args {
            ["erase", offset, len] => {
                let first = (number(offset) / u64::from(BLOCK)) as u32;
                let count = (number(len) / u64::from(BLOCK)) as u32;
                for block in first..first + count {
                    if self.is_bad(block) {
                        continue;
                    }
                    let stuck = self.faults.stuck_erases.iter_mut().find_map(|(page, n)| {
                        (*page / PAGES_PER_BLOCK == block && *n > 0).then(|| {
                            *n -= 1;
                            *page
                        })
                    });
                    if block == 0 {
                        self.block0_erases += 1;
                    }
                    let short =
                        block == 0 && self.faults.short_erases.contains(&self.block0_erases);
                    let op = match (stuck, short) {
                        (Some(kept), _) => Op::StuckErase { block, kept },
                        (None, true) => Op::ShortErase {
                            block,
                            page: SCAN_STEP / PAGE,
                            at: PAGE as usize + 2,
                            value: MARKER,
                        },
                        (None, false) => Op::Erase { block },
                    };
                    self.flash.apply(&op);
                    self.ops.push(op);
                }
                true
            }
            ["write", at, offset, len] => {
                let pages = self.good_pages(number(offset), number(len));
                let data = self.mem(number(at), number(len)).to_vec();
                for (page, data) in pages.into_iter().zip(data.chunks(PAGE as usize)) {
                    if data.iter().any(|&b| b != 0xff) {
                        self.flash.program(page, data);
                        self.ops.push(Op::Program {
                            page,
                            data: data.to_vec(),
                        });
                    }
                }
                true
            }
            ["read", at, offset, len] => {
                let pages = self.good_pages(number(offset), number(len));
                let mut ok = true;
                let mut out = Vec::new();
                for page in pages {
                    let p = self.flash.page(page).expect("a page of mtd0");
                    let (raw, read) = stock_read(p);
                    out.extend_from_slice(&raw[..PAGE as usize]);
                    ok &= read && !self.faults.failing_reads.contains(&page);
                }
                self.mem(number(at), out.len() as u64).copy_from_slice(&out);
                ok
            }
            ["read.raw", at, offset, count] => {
                let first = (number(offset) / page_len) as u32;
                let mut ok = true;
                let mut out = Vec::new();
                for page in first..first + number(count) as u32 {
                    let (raw, read) = stock_read(self.flash.page(page).expect("a page of mtd0"));
                    out.extend_from_slice(&raw);
                    ok &= read;
                }
                self.mem(number(at), out.len() as u64).copy_from_slice(&out);
                ok
            }
            ["read.oob", at, offset, len] => {
                assert_eq!(number(len), OOB as u64, "nand read.oob of a page's bytes");
                let page = (number(offset) / page_len) as u32;
                let oob = self
                    .flash
                    .page(page)
                    .expect("a page of mtd0")
                    .oob()
                    .to_vec();
                self.mem(number(at), OOB as u64).copy_from_slice(&oob);
                true
            }
            _ => panic!("nand {args:?}"),
        }
    }
}

fn zero_bits(bytes: &[u8]) -> u32 {
    bytes.iter().map(|b| b.count_zeros()).sum()
}

/// Page `p` and its out-of-band bytes as stock U-Boot's driver reads them,
/// and whether the read succeeds.
fn stock_read(p: &Page) -> (Vec<u8>, bool) {
    const LIMIT: u32 = 4;
    let oob = p.oob();
    let blank = match oob[2] {
        0 => false,
        0xff => true,
        _ => zero_bits(&oob[4..11]) <= LIMIT,
    };
    if !blank {
        let read = p.read();
        let mut raw = read.data.to_vec();
        raw.extend_from_slice(oob);
        return (raw, read.status != Status::Failed);
    }
    match zero_bits(p.data()) + zero_bits(&oob[..4]) <= LIMIT {
        true => (vec![0xff; RAW], true),
        false => (p.0.to_vec(), false),
    }
}

/// The ways each phase's script can go: [`Branch::SPARE`] for phase 1,
/// and [`Branch::FLIP`] for phase 2.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Branch {
    /// Every compare passes.
    Compares,
    /// A staged file fails its CRC check: the front loader in phase 1, H0
    /// in phase 2.
    BadFile,
    /// The filler's page already holds zeros, or stock's page of `0xff`.
    FillerCompares,
    /// The filler's page never reads back.
    FillerNever,
    /// The front loader's block never reads back.
    LoaderNever,
    /// The front header's block never reads back.
    HeaderNever,
    /// The front copy's blocks hold an older front copy, as a phone that
    /// returned to stock has them.
    StaleLoader,
    /// Block 0 never reads back.
    Block0Never,
    /// Block 0's first erase leaves the scan's second step, page 32, as
    /// stock left it.
    Page32Programmed,
    /// Block 0's first erase leaves page 32 with byte 2 `0xfe` and every
    /// other byte erased.
    Page32Marker,
    /// As [`Branch::Page32Marker`], after each try's erase and the last
    /// resort's first.
    Page32MarkerAlways,
    /// The front header file stands in H0's place.
    SwappedHeader,
}

impl Branch {
    pub const SPARE: [Branch; 7] = [
        Branch::Compares,
        Branch::BadFile,
        Branch::FillerCompares,
        Branch::FillerNever,
        Branch::LoaderNever,
        Branch::HeaderNever,
        Branch::StaleLoader,
    ];
    pub const FLIP: [Branch; 7] = [
        Branch::Compares,
        Branch::BadFile,
        Branch::Block0Never,
        Branch::Page32Programmed,
        Branch::Page32Marker,
        Branch::Page32MarkerAlways,
        Branch::SwappedHeader,
    ];
}

/// A boot's run: the flash the boot starts from, the erases and programs
/// in order, the flash they leave, and how `bootcmd` ended.  `ops` applied
/// to `start` give `end`.
pub struct Run {
    pub start: Snapshot,
    pub ops: Vec<Op>,
    pub end: Snapshot,
    pub ended: Ended,
    /// The environment the next boot reads: the one `saveenv` saved, or
    /// the one the boot started with.
    pub env: HashMap<String, String>,
    files: HashMap<String, Vec<u8>>,
    faults: Faults,
}

impl Run {
    /// The next boot of stock U-Boot, over the flash and the environment
    /// this boot left, with the same files and faults.
    pub fn again(&self) -> Run {
        boot(
            self.end.clone(),
            self.env.clone(),
            self.files.clone(),
            self.faults.clone(),
        )
    }
}

fn boot(
    start: Snapshot,
    env: HashMap<String, String>,
    files: HashMap<String, Vec<u8>>,
    faults: Faults,
) -> Run {
    let mut m = Machine::new(start.clone());
    m.env = env.clone();
    m.files = files.clone();
    m.faults = faults;
    let ended = m.boot();
    Run {
        start,
        ops: m.ops,
        end: m.flash,
        ended,
        env: m.saved.unwrap_or(env),
        files,
        faults: m.faults,
    }
}

/// Runs a phase's variables `vars`, `bootcmd` among them, at a boot of
/// stock U-Boot over `start` with the files `s` and the NAND's `faults`.
pub fn run(start: &Snapshot, s: &Staged, vars: &[(&str, String)], faults: Faults) -> Run {
    let mut env: HashMap<String, String> = STOCK_ENV
        .iter()
        .map(|(k, v)| ((*k).into(), (*v).into()))
        .collect();
    env.extend(vars.iter().map(|(k, v)| ((*k).into(), v.clone())));
    let files = s
        .files()
        .iter()
        .map(|(name, data)| (format!("boot/{name}"), data.to_vec()))
        .collect();
    boot(start.clone(), env, files, faults)
}

/// The files `s` with the first byte of the file `name` changed.
fn spoiled(s: &Staged, name: &str) -> Staged {
    let mut s = s.clone();
    let file = match name {
        LOADER_FILE => &mut s.loader,
        _ => &mut s.h0,
    };
    file[0] ^= 1;
    s
}

/// Runs phase 1, [`super::spare`] at arming `runs`, for `branch` from
/// `start`, a stock flash with the blocks of `p`, and the files `s`.
pub fn run_spare(start: &Snapshot, p: &Placement, s: &Staged, branch: Branch, runs: u32) -> Run {
    let fill_page = &start.pages()[(p.filler() / PAGE) as usize];
    let filler = super::filler(std::slice::from_ref(fill_page)).expect("a filler phase 1 takes");
    let zeros = filler == Filler::Zeros;
    let mut start = start.clone();
    let mut faults = Faults::default();
    let first = |block: u32| block * PAGES_PER_BLOCK;
    match branch {
        Branch::FillerCompares if zeros => start.write(p.filler(), &[0; PAGE as usize]),
        Branch::FillerCompares => {}
        Branch::FillerNever => {
            faults.failing_reads.insert(p.filler() / PAGE);
        }
        Branch::LoaderNever => {
            faults.failing_reads.insert(first(p.front_loader));
        }
        Branch::HeaderNever => {
            faults.failing_reads.insert(first(p.front_header));
        }
        Branch::StaleLoader => {
            let old: Vec<u8> = s.loader.iter().map(|b| b ^ 0x5a).collect();
            let device = start.read(0, BLOCK as usize).expect("block 0 reads");
            let mut header = vec![0; BLOCK as usize];
            let at = p.meet(p.front_header);
            let n = mtd0::copy_header(&device, at, p.front_loader * BLOCK, &old, &mut header)
                .expect("a stock block 0");
            if zeros {
                start.write(p.filler(), &[0; PAGE as usize]);
            }
            start.write(p.front_loader * BLOCK, &old);
            start.write(p.front_header * BLOCK, &header[..n]);
        }
        Branch::Compares | Branch::BadFile => {}
        _ => panic!("{branch:?} is phase 2's"),
    }
    let staged = match branch {
        Branch::BadFile => spoiled(s, LOADER_FILE),
        _ => s.clone(),
    };
    run(&start, &staged, &super::spare(p, s, filler, runs), faults)
}

/// Runs phase 2, [`super::flip`], for `branch` from `start`, a flash after
/// phase 1, and the files `s`.
pub fn run_flip(start: &Snapshot, s: &Staged, branch: Branch) -> Run {
    let mut faults = Faults::default();
    match branch {
        Branch::Block0Never => {
            faults.failing_reads.insert(0);
        }
        Branch::Page32Programmed => {
            faults.stuck_erases.insert(SCAN_STEP / PAGE, 1);
        }
        Branch::Page32Marker => faults.short_erases.extend([1]),
        Branch::Page32MarkerAlways => faults.short_erases.extend(1..=4),
        Branch::Compares | Branch::BadFile | Branch::SwappedHeader => {}
        _ => panic!("{branch:?} is phase 1's"),
    }
    let staged = match branch {
        Branch::BadFile => spoiled(s, H0_FILE),
        Branch::SwappedHeader => Staged {
            h0: s.header.clone(),
            ..s.clone()
        },
        _ => s.clone(),
    };
    run(start, &staged, &super::flip(s), faults)
}
