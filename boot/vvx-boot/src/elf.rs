//! The bytes that an ELF loads.

use core::ops::Range;

use object::LittleEndian;
use object::elf::{EM_ARM, FileHeader32, PT_LOAD};
use object::read::elf::{FileHeader, ProgramHeader};

/// The loaded bytes of an ARM ELF by physical address, without `.bss`.
/// The ELF starts at `memory`'s start and stays in `memory`.
pub fn code(elf: &[u8], memory: Range<u32>) -> Result<Vec<u8>, &'static str> {
    let e = LittleEndian;
    let header =
        FileHeader32::<LittleEndian>::parse(elf).map_err(|_| "not a 32-bit little-endian ELF")?;
    if header.e_machine(e) != EM_ARM {
        return Err("not ARM");
    }
    if header.e_entry(e) != memory.start {
        return Err("entry is not the link address");
    }
    let segments = header
        .program_headers(e, elf)
        .map_err(|_| "bad program headers")?;
    let mut code = Vec::new();
    for s in segments.iter().filter(|s| s.p_type(e) == PT_LOAD) {
        let (paddr, vaddr, memsz) = (s.p_paddr(e), s.p_vaddr(e), s.p_memsz(e));
        let bytes = s.data(e, elf).map_err(|_| "segment outside the file")?;
        let fits = |at: u32, len: u32| at.checked_add(len).is_some_and(|end| end <= memory.end);
        if !fits(vaddr, memsz) || !fits(paddr, bytes.len() as u32) {
            return Err("loads past the memory");
        }
        if bytes.is_empty() {
            continue;
        }
        let at = paddr
            .checked_sub(memory.start)
            .ok_or("loads below the link address")? as usize;
        code.resize(code.len().max(at + bytes.len()), 0);
        code[at..at + bytes.len()].copy_from_slice(bytes);
    }
    Ok(code)
}
