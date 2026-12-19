mod bind;
mod ccfg;
mod emit;
mod ifconv;
mod ir;
mod isel;
mod kernel;
mod legalize;
mod mir;
mod modes;
mod opt;
mod regalloc;

use anyhow::{Context, Result, anyhow, bail};
use clap::Parser;
use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use std::path::PathBuf;

static RUNTIME: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rt.bc"));

fn number(s: &str) -> Result<u32, String> {
    let r = match s.strip_prefix("0x") {
        Some(hex) => u32::from_str_radix(hex, 16),
        None => s.parse(),
    };
    r.map_err(|e| e.to_string())
}

/// Indices and ranges of indices, e.g., `0x81-0x85,0x89-0xff`, in order.
fn cliw_indices(s: &str) -> Result<Vec<usize>, String> {
    let mut out = Vec::new();
    for part in s.split(',') {
        let index = |t: &str| number(t.trim()).map(|v| v as usize);
        match part.split_once('-') {
            Some((a, b)) => out.extend(index(a)?..=index(b)?),
            None => out.push(index(part)?),
        }
    }
    match out.iter().find(|&&i| i >= carmel::cliw::ENTRIES) {
        Some(i) => Err(format!("CLIW index {i:#x} is past the table")),
        None => Ok(out),
    }
}

fn define(s: &str) -> Result<(String, u32), String> {
    let (name, addr) = s.split_once('=').ok_or("expected NAME=ADDRESS")?;
    Ok((name.to_string(), number(addr)?))
}

/// Compile LLVM IR to Carmel assembly.
#[derive(Parser)]
struct Args {
    /// LLVM bitcode or textual IR; several files are linked
    #[arg(required = true)]
    inputs: Vec<PathBuf>,
    /// Assembly output
    #[arg(short, long)]
    output: PathBuf,
    /// Write symbol addresses to this file
    #[arg(long)]
    map: Option<PathBuf>,
    /// Functions to compile, with everything they reach; the default is
    /// every externally visible function without a Rust-mangled name
    #[arg(long = "root")]
    roots: Vec<String>,
    /// Program address of the code
    #[arg(long, value_parser = number, default_value = "0x6000")]
    code_base: u32,
    /// Program address where the code must end; downloaded code runs
    /// below 0x8000 only
    #[arg(long, value_parser = number, default_value = "0x8000")]
    code_limit: u32,
    /// Data address of the globals
    #[arg(long, value_parser = number, default_value = "0x4440")]
    data_base: u32,
    /// Address of a function or global.  A function with a body is then
    /// not compiled, unless the function is a root
    #[arg(long = "define", value_parser = define, value_name = "NAME=ADDRESS")]
    defines: Vec<(String, u32)>,
    /// Program address for one compiled function; the others follow one
    /// another from the code base
    #[arg(long = "place", value_parser = define, value_name = "NAME=ADDRESS")]
    places: Vec<(String, u32)>,
    /// CLIW indices for the definitions of the multiply-accumulate loops,
    /// which take the first ones
    #[arg(long, default_value = kernel::FREE)]
    cliw_free: String,
    /// A table of CLIW definitions (`firmware/cliw.txt`), whose named
    /// entries give the definitions of the loops
    #[arg(long)]
    cliw: Option<PathBuf>,
    /// Registers of functions that do not follow the calling convention;
    /// see docs/src/content/docs/dev-guide/carmel-cc.md, "Bindings"
    #[arg(long)]
    bindings: Option<PathBuf>,
    /// Every data word that the program reaches lies below 0x8000, so
    /// that byte addresses reach all data; see
    /// docs/src/content/docs/dev-guide/carmel-cc.md, "High addresses"
    #[arg(long)]
    low_data: bool,
    /// Print each function before register allocation
    #[arg(long, hide = true)]
    dump_mir: bool,
}

fn main() -> Result<()> {
    let args = Args::parse();
    kernel::allocate(&cliw_indices(&args.cliw_free).map_err(anyhow::Error::msg)?)?;
    if let Some(path) = &args.cliw {
        let text = std::fs::read_to_string(path).with_context(|| path.display().to_string())?;
        let table =
            carmel::cliw::parse_table(&text).map_err(|e| anyhow!("{}: {e}", path.display()))?;
        kernel::take(table.names)?;
    }
    let mut inputs = Vec::new();
    for path in &args.inputs {
        inputs.push((
            path.clone(),
            std::fs::read(path).with_context(|| path.display().to_string())?,
        ));
    }
    inputs.push((PathBuf::from("<runtime>"), RUNTIME.to_vec()));
    let m = ir::Module::load(&inputs)?;
    m.run_passes("function(lower-constant-intrinsics,lower-atomic,scalarizer)")?;

    let mut defines: HashMap<String, u32> = args.defines.iter().cloned().collect();
    let mut bindings = HashMap::new();
    if let Some(path) = &args.bindings {
        let context = || path.display().to_string();
        bindings = bind::parse(&std::fs::read_to_string(path).with_context(context)?)
            .with_context(context)?;
        for (name, b) in &bindings {
            if m.function(name).is_none() {
                bail!("{}: no function {name} in the input", path.display());
            }
            if let Some(addr) = b.address
                && defines
                    .insert(name.clone(), addr)
                    .is_some_and(|a| a != addr)
            {
                bail!("--define and {} give {name} two addresses", path.display());
            }
        }
    }

    let mut full = HashSet::new();
    for (name, b) in &bindings {
        if b.ccfg1_full {
            full.insert(*defines.get(name).ok_or_else(|| {
                anyhow!("{name}: ccfg1_full needs the address of a function without a body")
            })?);
        }
    }

    let mut roots = args.roots.clone();
    if roots.is_empty() {
        for f in m.functions() {
            let name = ir::name(f);
            let mangled = name.starts_with("_R") || name.starts_with("_ZN");
            let runtime = name.starts_with("__carmel_")
                || ["memcpy", "memmove", "memset", "memcmp", "bcmp"].contains(&name.as_str());
            let defined = defines.contains_key(&name);
            if !ir::is_declaration(f)
                && !ir::linkage_is_local(f)
                && !mangled
                && !runtime
                && !defined
            {
                roots.push(name);
            }
        }
    }

    let opts = isel::Options {
        data_base: args.data_base,
        low_data: args.low_data,
        defines,
        bindings,
        dump: args.dump_mir,
    };
    let mut cc = isel::Compiler::new(&m, opts);
    for name in &roots {
        let f = m
            .function(name)
            .ok_or_else(|| anyhow!("no function {name}"))?;
        if ir::is_declaration(f) {
            bail!("{name} has no body");
        }
        // Code outside the module calls a root, with any pointer.
        for i in ir::nonnull_promises(f) {
            let place = match i {
                0 => "result".to_string(),
                i => format!("parameter {i}"),
            };
            eprintln!(
                "warning: {name}: {place} is a reference or NonNull, which is never data \
                 address 0 for the optimizer; take a raw pointer where a caller may pass 0"
            );
        }
        cc.root(f);
    }
    cc.run()?;

    for (name, at) in &args.places {
        let unit = cc
            .units
            .iter_mut()
            .find(|u| u.name == *name)
            .ok_or_else(|| anyhow!("--place {name}: no such function is compiled"))?;
        if at % 2 != 0 {
            bail!("--place {name}: 0x{at:x} is odd; a function starts at an even address");
        }
        unit.at = Some(*at);
    }
    let escaped = cc
        .data
        .iter()
        .filter_map(|w| match w {
            isel::DataWord::Lab(l) => Some(l.clone()),
            _ => None,
        })
        .collect();
    ccfg::add_settles(
        &mut cc.units,
        &roots.iter().cloned().collect(),
        &escaped,
        &full,
    );
    let layout = emit::layout(&cc.units, args.code_base);
    let mut spans: Vec<(u32, u32, &str)> = cc
        .units
        .iter()
        .zip(&layout.spans)
        .map(|(u, (start, end))| (*start, *end, u.name.as_str()))
        .collect();
    spans.sort();
    for pair in spans.windows(2) {
        if pair[1].0 < pair[0].1 {
            bail!(
                "{} at 0x{:x}..0x{:x} overlaps {} at 0x{:x}",
                pair[0].2,
                pair[0].0,
                pair[0].1,
                pair[1].2,
                pair[1].0
            );
        }
    }
    let limit = args.code_limit;
    if let Some((_, end, name)) = spans.iter().find(|(_, end, _)| *end > limit) {
        bail!("{name} ends at 0x{end:x}, behind the code limit 0x{limit:x}");
    }
    let mut out = format!("\t.pram\n{}", layout.text);
    if !cc.data.is_empty() {
        write!(out, "\t.dram\n\t.org 0x{:04x}\n", args.data_base)?;
        for row in cc.data.chunks(8) {
            let words: Vec<String> = row
                .iter()
                .map(|w| match w {
                    isel::DataWord::Lit(v) => format!("0x{v:04x}"),
                    isel::DataWord::Lab(l) => format!("0x{:04x}", layout.labels[l]),
                })
                .collect();
            writeln!(out, "\t.word {}", words.join(", "))?;
        }
    }
    // The definitions that the compiled loops reference.
    if !cc.cliw.is_empty() {
        out.push_str("\t.pram\n");
        for (def, value) in &cc.cliw {
            let at = carmel::source::CLIW_BASE + 4 * def.index() as u32;
            writeln!(out, "\t.org 0x{at:06x}\t// {}", def.name())?;
            for half in carmel::cliw::to_image(*value).chunks(3) {
                writeln!(
                    out,
                    "\t.cliw 0x{:04x}{:04x}{:04x}",
                    half[0], half[1], half[2]
                )?;
            }
        }
    }
    std::fs::write(&args.output, out)?;

    if let Some(path) = &args.map {
        // A function's row has a third column: the size in program
        // addresses.
        let mut rows: Vec<(u32, String, Option<u32>)> = cc
            .units
            .iter()
            .zip(&layout.spans)
            .map(|(u, (start, end))| (*start, u.name.clone(), Some(end - start)))
            .collect();
        rows.push((layout.end, "__code_end".into(), None));
        let data_end = args.data_base + cc.data.len() as u32;
        rows.push((data_end, "__data_end".into(), None));
        rows.extend(cc.global_names.iter().map(|(n, a)| (*a, n.clone(), None)));
        rows.sort();
        let mut map = String::new();
        for (addr, name, size) in rows {
            match size {
                Some(size) => writeln!(map, "{addr:04x} {name} {size}")?,
                None => writeln!(map, "{addr:04x} {name}")?,
            }
        }
        std::fs::write(path, map)?;
    }
    Ok(())
}
