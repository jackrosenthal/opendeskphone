//! The command line that the loader passes in the ATAG list.

const ATAG_NONE: u32 = 0;
const ATAG_CMDLINE: u32 = 0x5441_0009;

/// # Safety
///
/// `tags` is the address of an ATAG list, which no other code changes.
pub unsafe fn cmdline(mut tags: *const u32) -> &'static str {
    // SAFETY: each tag starts with its length in words and its kind.
    unsafe {
        loop {
            let (words, kind) = (tags.read() as usize, tags.add(1).read());
            match kind {
                ATAG_NONE => return "",
                ATAG_CMDLINE => {
                    let len = words.saturating_sub(2) * 4;
                    let text = core::slice::from_raw_parts(tags.add(2).cast(), len);
                    let text = text.split(|&b| b == 0).next().unwrap_or_default();
                    return core::str::from_utf8(text).unwrap_or_default();
                }
                _ => tags = tags.add(words.max(1)),
            }
        }
    }
}
