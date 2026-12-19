use std::path::{Path, PathBuf};
use std::process::ExitCode;

use carmel::Symbols;
use clap::{Parser, Subcommand};

/// Disassemble and assemble VINETIC EDSP firmware.
#[derive(Parser)]
#[command(name = "carmel")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Download images to assembly source
    Dis {
        pram: PathBuf,
        dram: PathBuf,
        /// File of "address name" lines
        #[arg(short, long)]
        symbols: Option<PathBuf>,
        /// Write the size suffix on every instruction that names a label,
        /// for source that assembles at other addresses
        #[arg(long)]
        pin_sizes: bool,
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    /// Assembly source to download images
    Asm {
        source: PathBuf,
        pram: PathBuf,
        dram: PathBuf,
        /// Accept the encodings that the chip executes differently from
        /// their text
        #[arg(long)]
        allow_unsafe_encodings: bool,
    },
    /// Encode a table of CLIW definitions: lines `KEY: DEFINITION`, as
    /// docs/src/content/docs/dev-guide/cliw.md, "Text form", writes them,
    /// with an index or a name as the key.  Prints each key, the 96 bits,
    /// and the text that the bits decode to
    Cliw {
        table: Option<PathBuf>,
        /// Print the syntax forms of the MAC and ALU sub-instructions
        #[arg(long, conflicts_with = "table")]
        forms: bool,
    },
}

type Error = Box<dyn std::error::Error>;

fn read(path: &Path) -> Result<Vec<u8>, Error> {
    std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()).into())
}

fn write(path: &Path, data: impl AsRef<[u8]>) -> Result<(), Error> {
    std::fs::write(path, data).map_err(|e| format!("{}: {e}", path.display()).into())
}

fn symbols(path: Option<&Path>) -> Result<Symbols, Error> {
    match path {
        Some(path) => Symbols::load(path).map_err(|e| format!("{}: {e}", path.display()).into()),
        None => Ok(Symbols::default()),
    }
}

fn emit(output: Option<&Path>, text: &str) -> Result<(), Error> {
    match output {
        Some(path) => write(path, text),
        None => Ok(std::io::Write::write_all(
            &mut std::io::stdout().lock(),
            text.as_bytes(),
        )?),
    }
}

fn run(cli: Cli) -> Result<(), Error> {
    match cli.command {
        Command::Dis {
            pram,
            dram,
            symbols: names,
            pin_sizes,
            output,
        } => {
            let mut syms = symbols(names.as_deref())?;
            let options = carmel::source::Options { pin_sizes };
            let lines = carmel::source::lines(&read(&pram)?, &read(&dram)?, &mut syms, &options)?;
            let text: String = lines.into_iter().map(|l| l.text + "\n").collect();
            emit(output.as_deref(), &text)
        }
        Command::Asm {
            source,
            pram,
            dram,
            allow_unsafe_encodings,
        } => {
            let text = String::from_utf8(read(&source)?)?;
            let (pram_image, dram_image) = match allow_unsafe_encodings {
                true => carmel::assemble_unchecked(&text)?,
                false => carmel::assemble(&text)?,
            };
            write(&pram, pram_image)?;
            write(&dram, dram_image)
        }
        Command::Cliw { table, forms } => {
            if forms {
                let [mac, alu] = carmel::cliw::templates();
                let text: String = mac
                    .iter()
                    .map(|t| format!("MAC {t}\n"))
                    .chain(alu.iter().map(|t| format!("ALU {t}\n")))
                    .collect();
                return emit(None, &text);
            }
            let path = table.ok_or("name a table file, or --forms")?;
            let text = String::from_utf8(read(&path)?)?;
            let table =
                carmel::cliw::parse_table(&text).map_err(|e| format!("{}: {e}", path.display()))?;
            let none = std::collections::BTreeSet::new();
            let mut out = String::new();
            let keys = table
                .indices
                .into_iter()
                .map(|(i, v)| (format!("0x{i:02x}"), v));
            for (key, value) in keys.chain(table.names) {
                let text = carmel::cliw::decode_definition(value, &none)?;
                out += &format!("{key} 0x{value:024x} {text}\n");
            }
            emit(None, &out)
        }
    }
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}
