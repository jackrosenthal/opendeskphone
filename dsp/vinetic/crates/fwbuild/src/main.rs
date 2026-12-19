//! Build the download images of the Rust firmware from empty images.
//! `docs/src/content/docs/dev-guide/vinetic.md` describes the build.

mod image;
mod interface;
mod stack;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail, ensure};
use carmel::source::{CLIW_BASE, VECTORS_END};
use carmel::{Layout, Segment, Symbols};
use clap::Parser;

use image::CODE_LIMIT;
use interface::Words;

#[derive(Parser)]
#[command(about = "Build the firmware images from the Rust code and the tables of the firmware")]
struct Args {
    /// Directory for pram.bin, dram.bin, firmware.s, and firmware.map
    #[arg(long, default_value = concat!(env!("CARGO_MANIFEST_DIR"), "/../../target/firmware"))]
    out: PathBuf,
    /// Data address for the globals of the Rust code
    #[arg(long, value_parser = number)]
    data_base: Option<u32>,
    /// The firmware crate, with ports.toml, layout.toml, and bindings.toml
    #[arg(long, default_value = concat!(env!("CARGO_MANIFEST_DIR"), "/../../firmware"))]
    firmware: PathBuf,
    /// Names of the ROM routines
    #[arg(long, default_value = concat!(env!("CARGO_MANIFEST_DIR"), "/../../symbols/rom.sym"))]
    symbols: PathBuf,
    /// The compiler; the default builds the one in this repository
    #[arg(long)]
    cc: Option<PathBuf>,
}

fn number(s: &str) -> Result<u32, String> {
    match s.strip_prefix("0x") {
        Some(hex) => u32::from_str_radix(hex, 16),
        None => s.parse(),
    }
    .map_err(|e| e.to_string())
}

/// The first program address of the mask ROM.
const ROM_START: u32 = 0xa000;

fn run(cmd: &mut Command) -> Result<String> {
    let out = cmd.output().with_context(|| format!("{cmd:?}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        bail!(
            "{}: {}",
            cmd.get_program().to_string_lossy(),
            if err.trim().is_empty() {
                out.status.to_string()
            } else {
                err.trim().to_owned()
            }
        );
    }
    // The compiler's warnings.
    for line in String::from_utf8_lossy(&out.stderr).lines() {
        if line.starts_with("warning:") {
            eprintln!("{line}");
        }
    }
    Ok(String::from_utf8(out.stdout)?)
}

/// Build the crate and `core` for msp430, and return the bitcode files.
fn bitcode(krate: &Path) -> Result<Vec<PathBuf>> {
    let target = krate.join("target").join("firmware");
    // RUSTC_BOOTSTRAP lets the stable compiler, whose LLVM matches the
    // system's, take -Z build-std.
    let text = run(Command::new("cargo")
        .args([
            "build",
            "--release",
            "--lib",
            "-Z",
            "build-std=core",
            "--target",
            "msp430-none-elf",
        ])
        .arg("--message-format=json")
        .arg("--target-dir")
        .arg(&target)
        .current_dir(krate)
        .env("RUSTC_BOOTSTRAP", "1")
        .env(
            "RUSTFLAGS",
            // Data address 0 is memory; see
            // docs/src/content/docs/dev-guide/carmel-cc.md.  The compiler
            // takes no aliases, which merged functions become.
            "--emit=llvm-bc -Cllvm-args=-force-attribute=null_pointer_is_valid \
             -Zmerge-functions=disabled",
        ))?;
    let mut files = Vec::new();
    for line in text.lines() {
        let msg: serde_json::Value = serde_json::from_str(line)?;
        let name = msg["target"]["name"]
            .as_str()
            .unwrap_or_default()
            .replace('-', "_");
        let outputs: Vec<&Path> = msg["filenames"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|f| f.as_str().map(Path::new))
            .collect();
        let is_lib = outputs
            .iter()
            .any(|f| f.extension().is_some_and(|e| e == "rlib"));
        if msg["reason"] != "compiler-artifact" || name == "compiler_builtins" || !is_lib {
            continue;
        }
        // The bitcode `<name>-<hash>.bc` sits beside `lib<name>-<hash>.rmeta`.
        let bc = outputs
            .iter()
            .filter_map(|f| {
                let stem = f.file_stem()?.to_str()?.strip_prefix("lib")?;
                stem.contains('-')
                    .then(|| f.with_file_name(format!("{stem}.bc")))
            })
            .find(|p| p.exists());
        files.push(bc.with_context(|| format!("no bitcode for {name} beside {outputs:?}"))?);
    }
    Ok(files)
}

/// The compiled Rust code.
struct Code {
    /// Assembly source of `layout`.
    text: String,
    layout: Layout,
    /// Functions, globals, `__trap`, and `__code_end`.
    symbols: BTreeMap<String, u32>,
    /// The size of each function in program addresses.
    sizes: BTreeMap<String, u32>,
}

/// Indices as a list of ranges, e.g., `0x81-0x85,0x89-0xff`.
fn index_list(indices: &BTreeSet<usize>) -> String {
    let runs = image::runs(indices.iter().map(|&i| i as u32));
    let parts: Vec<String> = runs
        .iter()
        .map(|r| match r.len() {
            1 => format!("{:#04x}", r.start),
            _ => format!("{:#04x}-{:#04x}", r.start, r.end - 1),
        })
        .collect();
    parts.join(",")
}

/// The definitions of program segments in the CLIW memory, by index.
fn cliw_definitions(segs: &[Segment]) -> Result<BTreeMap<usize, u128>> {
    let mut out = BTreeMap::new();
    for seg in segs {
        let (defs, rest) = seg.words.as_chunks::<6>();
        ensure!(
            rest.is_empty() && (seg.addr - CLIW_BASE).is_multiple_of(4),
            "CLIW words at {:#x} are not whole definitions",
            seg.addr
        );
        let first = ((seg.addr - CLIW_BASE) / 4) as usize;
        for (k, words) in defs.iter().enumerate() {
            out.insert(first + k, carmel::cliw::from_image(words));
        }
    }
    Ok(out)
}

/// The CLIW table: the definitions of `cliw.txt` and the compiler's, with
/// `nop` between them.  Returns the segment and a note.
fn cliw_table(
    rom: &BTreeSet<usize>,
    clean: &BTreeMap<usize, u128>,
    compiled: &BTreeMap<usize, u128>,
) -> Result<(Option<Segment>, String)> {
    let mut table = clean.clone();
    for (index, value) in compiled {
        ensure!(
            !rom.contains(index) && table.insert(*index, *value).is_none(),
            "the compiler's CLIW definition {index:#04x} takes an index of the ROM or of cliw.txt"
        );
    }
    let missing: BTreeSet<usize> = rom
        .iter()
        .filter(|i| !clean.contains_key(i))
        .copied()
        .collect();
    ensure!(
        missing.is_empty(),
        "CLIW table: definitions {} of the ROM have no source in cliw.txt",
        index_list(&missing)
    );
    let Some(&last) = table.keys().last() else {
        return Ok((None, String::new()));
    };
    let nop = carmel::cliw::encode_definition("nop")?;
    let words: Vec<u16> = (0..=last)
        .flat_map(|i| carmel::cliw::to_image(*table.get(&i).unwrap_or(&nop)))
        .collect();
    let note = format!(
        "CLIW table, program 0x{CLIW_BASE:06x}..0x{:06x}: {} definitions from cliw.txt, {} of the compiler ({}), {} nop.",
        CLIW_BASE + 4 * (last as u32 + 1),
        clean.len(),
        compiled.len(),
        index_list(&compiled.keys().copied().collect()),
        last + 1 - table.len()
    );
    Ok((
        Some(Segment {
            addr: CLIW_BASE,
            words,
        }),
        note,
    ))
}

/// Compile every exported function of the firmware crate from `base` on,
/// with `rom` as the addresses of the ROM routines and the compiler's CLIW
/// definitions at the indices of `cliw_free`.
fn compile(
    args: &Args,
    rom: &BTreeMap<String, u32>,
    base: u32,
    cliw_free: &BTreeSet<usize>,
) -> Result<Code> {
    let cc = match &args.cc {
        Some(cc) => cc.clone(),
        None => {
            let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
            let text = run(Command::new("cargo")
                .args(["build", "--release", "-q", "-p", "carmel-cc"])
                .arg("--message-format=json")
                .current_dir(&root))?;
            text.lines()
                .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                .find_map(|msg| Some(PathBuf::from(msg["executable"].as_str()?)))
                .context("cargo built no carmel-cc executable")?
        }
    };
    let (s_path, map_path) = (args.out.join("rust.s"), args.out.join("rust.map"));
    let mut cmd = Command::new(cc);
    cmd.args(bitcode(&args.firmware)?)
        .arg("-o")
        .arg(&s_path)
        .arg("--map")
        .arg(&map_path)
        .arg(format!("--code-base={base:#x}"))
        .arg(format!("--cliw-free={}", index_list(cliw_free)))
        .arg("--cliw")
        .arg(args.firmware.join("cliw.txt"))
        // The end is checked below, with the reason.
        .arg("--code-limit=0x10000");
    if let Some(base) = args.data_base {
        cmd.arg(format!("--data-base={base:#x}"));
    }
    let bindings = args.firmware.join("bindings.toml");
    if bindings.exists() {
        cmd.arg("--bindings").arg(bindings);
    }
    cmd.args(rom.iter().map(|(n, a)| format!("--define={n}={a:#x}")));
    run(&mut cmd)?;

    let mut symbols = BTreeMap::new();
    let mut sizes = BTreeMap::new();
    for line in fs::read_to_string(&map_path)?.lines() {
        // A function's line has a third field: the size.
        let mut fields = line.split(' ');
        let addr = fields.next().context("map line")?;
        let name = fields.next().context("map line")?;
        symbols.insert(name.to_string(), u32::from_str_radix(addr, 16)?);
        if let Some(size) = fields.next() {
            sizes.insert(name.to_string(), size.parse::<u32>()?);
        }
    }
    let end = symbols["__code_end"];
    ensure!(
        end <= CODE_LIMIT,
        "the code ends at 0x{end:04x}; downloaded code runs below 0x{CODE_LIMIT:04x} only"
    );
    let equs = rom.iter().fold(String::new(), |mut s, (n, a)| {
        let _ = writeln!(s, "\t.equ {n}, 0x{a:04x}");
        s
    });
    let text = format!("{equs}{}", fs::read_to_string(&s_path)?);
    let layout = carmel::layout(&text).context("assembling the Rust code")?;
    ensure!(
        layout.dram.is_empty() || args.data_base.is_some(),
        "the Rust code has globals; name a free data address with --data-base"
    );
    Ok(Code {
        text,
        layout,
        symbols,
        sizes,
    })
}

/// Words of the memory-check list.
const MEMORY_CHECK_WORDS: u32 = 14;

/// The memory-check list: the code, the CLIW table, and up to four data
/// ranges, each from the first to the last address.
fn memory_check(
    code: Range<u32>,
    cliw: Option<Range<u32>>,
    data: &[Range<u32>],
) -> Result<Vec<u16>> {
    ensure!(
        data.len() <= 4,
        "the data tables lie in {} ranges; the memory check takes 4",
        data.len()
    );
    let last = |r: &Range<u32>, step: u32| r.end - step;
    let (cliw_start, cliw_last) = cliw.map_or((0, 0), |c| (c.start, last(&c, 2)));
    let mut words = vec![
        code.start as u16,
        last(&code, 2) as u16,
        cliw_start as u16,
        (cliw_start >> 16) as u16,
        cliw_last as u16,
        (cliw_last >> 16) as u16,
    ];
    for i in 0..4 {
        match data.get(i) {
            Some(r) => words.extend([r.start as u16, last(r, 1) as u16]),
            // An empty range: first and last equal.
            None => words.extend([0, 0]),
        }
    }
    Ok(words)
}

/// Runs of `tables` that only words of `omitted` separate, joined.
fn check_ranges(tables: &[Range<u32>], omitted: &[Range<u32>]) -> Vec<Range<u32>> {
    let mut sorted = tables.to_vec();
    sorted.sort_by_key(|r| r.start);
    let mut out: Vec<Range<u32>> = Vec::new();
    for r in sorted {
        match out.last_mut() {
            Some(prev) if (prev.end..r.start).all(|a| omitted.iter().any(|o| o.contains(&a))) => {
                prev.end = prev.end.max(r.end)
            }
            _ => out.push(r),
        }
    }
    out
}

/// The frame and the deepest path of each Rust function.
fn stack_report(code: &Code) -> String {
    let lines = code.text.lines().map(|l| (l, stack::compiled_size(l)));
    let frames: BTreeMap<String, stack::Frame> =
        stack::functions(lines, &|l| code.sizes.contains_key(l))
            .iter()
            .map(|(name, items)| {
                let own = format!("{name}_");
                let local = |l: &str| l.starts_with(&own) && !code.symbols.contains_key(l);
                (name.clone(), stack::frame(items, &local))
            })
            .collect();
    let find = |name: &str| frames.get(name).cloned();
    let mut out = String::from(
        "Stack words of each exported function: the frame, and the deepest path;\n+ marks a path that enters the ROM or calls through a pointer.\n",
    );
    for (name, frame) in frames.iter().filter(|(n, _)| !n.starts_with("_R")) {
        let path = stack::path(name, &find);
        let _ = writeln!(
            out,
            "{name:<34} {:>3} {:>4}{}",
            frame.own,
            path.words,
            if path.open { "+" } else { "" }
        );
    }
    out
}

fn main() -> Result<()> {
    let args = Args::parse();
    let read = |name: &str| -> Result<String> {
        let path = args.firmware.join(name);
        fs::read_to_string(&path).with_context(|| path.display().to_string())
    };
    let ports: interface::Ports = toml::from_str(&read("ports.toml")?).context("ports.toml")?;
    let layout: interface::Layout = toml::from_str(&read("layout.toml")?).context("layout.toml")?;
    let names = Symbols::load(&args.symbols).with_context(|| args.symbols.display().to_string())?;
    let rom: BTreeMap<String, u32> = names
        .named()
        .filter(|(a, n)| *a >= i64::from(ROM_START) && !n.is_empty())
        .map(|(a, n)| (n.to_string(), a as u32))
        .collect();
    fs::create_dir_all(&args.out)?;

    let rom_cliw = ports.cliw.rom()?;
    let clean = carmel::cliw::parse_table(&read("cliw.txt")?)
        .context("cliw.txt")?
        .indices;
    let cliw_free = (0..carmel::cliw::ENTRIES)
        .filter(|i| !rom_cliw.contains(i) && !clean.contains_key(i))
        .collect();
    let code = compile(&args, &rom, VECTORS_END, &cliw_free)?;
    let resolve = |target: &str| -> Result<u32> {
        if let Some(&a) = code.symbols.get(target) {
            return Ok(a);
        }
        match names.addr(target) {
            Some(a) if a >= i64::from(ROM_START) => Ok(a as u32),
            _ => bail!("{target} is neither a Rust function nor a ROM routine"),
        }
    };

    // Program memory: the vector table, the code, and the CLIW table.
    let vectors = interface::vectors(&ports, VECTORS_END, &resolve)?;
    let vector_layout = carmel::layout(&vectors).context("assembling the vector table")?;
    let mut pram: Vec<Segment> = vector_layout.pram;
    let (compiled, code_segs): (Vec<Segment>, Vec<Segment>) = code
        .layout
        .pram
        .iter()
        .cloned()
        .partition(|s| s.addr >= CLIW_BASE);
    pram.extend(code_segs);
    let code_end = code.symbols["__code_end"];

    let (table, cliw_note) = cliw_table(&rom_cliw, &clean, &cliw_definitions(&compiled)?)?;
    let cliw = table.as_ref().map(image::span);
    pram.extend(table);

    // Data memory: the tables, the generated blocks, and the globals.
    let mut words = Words::new();
    interface::tables(&ports, &layout, &resolve, &mut words)?;
    for b in tables::blocks() {
        interface::put(&mut words, b.addr, &b.words, &b.name)?;
    }
    let omitted = layout.omitted();
    // The list covers itself too.
    let list_at = ports.memory_check.addr;
    let mut checked: Vec<u32> = words.keys().copied().collect();
    checked.extend(list_at..list_at + MEMORY_CHECK_WORDS);
    checked.sort();
    checked.dedup();
    let check = check_ranges(&image::runs(checked), &omitted);
    let list = memory_check(VECTORS_END..code_end, cliw.clone(), &check)?;
    interface::put(
        &mut words,
        ports.memory_check.addr,
        &list,
        "memory-check list",
    )?;
    for seg in &code.layout.dram {
        interface::put(&mut words, seg.addr, &seg.words, "Rust globals")?;
    }
    if let Some((a, (_, what))) = words.iter().find(|(a, _)| tables::ROM.contains(a)) {
        bail!("{what} writes data 0x{a:04x}, which the chip serves from its data ROM");
    }
    let data: BTreeMap<u32, u16> = words.iter().map(|(a, (w, _))| (*a, *w)).collect();

    let built = Layout {
        pram: image::join(pram),
        dram: image::data_segments(&data),
        // The download's two words in front of the CRC, which the driver
        // calls dummy words; the boot loader writes them behind the last
        // record.
        trailer: vec![0, 0],
        ..Layout::default()
    };
    let (pram_bin, dram_bin) = built.images()?;
    fs::write(args.out.join("pram.bin"), pram_bin)?;
    fs::write(args.out.join("dram.bin"), dram_bin)?;
    fs::write(
        args.out.join("firmware.s"),
        format!("{vectors}{}", code.text),
    )?;
    let mut by_addr: Vec<(&String, &u32)> = code.symbols.iter().collect();
    by_addr.sort_by_key(|(n, a)| (**a, n.starts_with("__")));
    let map = by_addr.iter().fold(String::new(), |mut s, (n, a)| {
        let _ = writeln!(s, "{a:04x} {n}");
        s
    });
    fs::write(args.out.join("firmware.map"), map)?;

    print!("{}", stack_report(&code));
    println!();
    let functions = code.sizes.len();
    let sizes: u32 = code.sizes.values().sum();
    println!("Sizes are program addresses; two make a 48-bit program word.");
    println!(
        "Code: {functions} functions of {sizes} addresses, and the runtime, at 0x{VECTORS_END:04x}..0x{code_end:04x}; free below 0x{CODE_LIMIT:04x}: {} addresses.",
        CODE_LIMIT - code_end
    );
    let mut by_table: BTreeMap<&str, usize> = BTreeMap::new();
    for (_, what) in words.values() {
        *by_table.entry(what.as_str()).or_default() += 1;
    }
    println!(
        "Data: {} words in {} tables; the memory check covers {}.",
        words.len(),
        by_table.len(),
        check
            .iter()
            .map(|r| format!("0x{:04x}..0x{:04x}", r.start, r.end))
            .collect::<Vec<_>>()
            .join(", ")
    );
    if !cliw_note.is_empty() {
        println!("{cliw_note}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn omitted_words_join_ranges() {
        let tables = [0x10..0x14, 0x16..0x18, 0x30..0x32];
        let omitted = [0x14..0x16, 0x20..0x30];
        // 0x18..0x20 is not omitted, so the last range stays apart.
        assert_eq!(check_ranges(&tables, &omitted), [0x10..0x18, 0x30..0x32]);
    }

    #[test]
    fn memory_check_lists_last_addresses() {
        let data = [0x78..0x2d2, 0x42c6..0x42d6];
        let list = memory_check(0xca..0x7000, Some(0xe8_0000..0xe8_0224), &data).unwrap();
        assert_eq!(
            list,
            [
                0xca, 0x6ffe, 0, 0xe8, 0x222, 0xe8, 0x78, 0x2d1, 0x42c6, 0x42d5, 0, 0, 0, 0
            ]
        );
        assert!(memory_check(0..2, None, &[0..1, 2..3, 4..5, 6..7, 8..9]).is_err());
    }
}
