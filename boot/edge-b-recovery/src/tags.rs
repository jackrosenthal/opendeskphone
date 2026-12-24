//! The loader's options for the program, on the kernel command line in the
//! ATAG list.

use odp_boot_slots::cmdline::Cause;
use semver::Version;

const NONE: u32 = 0;
const CMDLINE: u32 = 0x5441_0009;

pub struct Options {
    pub cause: Cause,
    /// The loader's version.
    pub version: Version,
}

impl Options {
    /// # Safety
    ///
    /// `tags` is an ATAG list.
    pub unsafe fn read(tags: *const u32) -> Options {
        // SAFETY: by the caller's promise.
        let cmdline = unsafe { cmdline(tags) };
        let mut words = cmdline.split(' ');
        let version = words.find_map(|word| word.strip_prefix("odp.loader="));
        let version = version.and_then(|v| Version::parse(v).ok());
        Options {
            cause: Cause::parse(cmdline),
            version: version.unwrap_or(Version::new(0, 0, 0)),
        }
    }
}

/// # Safety
///
/// As for [`Options::read`].
unsafe fn cmdline(mut tags: *const u32) -> &'static str {
    // SAFETY: each tag has its length in words and its kind in front.
    unsafe {
        loop {
            let (words, kind) = (tags.read() as usize, tags.add(1).read());
            if kind == NONE || words < 2 {
                return "";
            }
            if kind == CMDLINE {
                let text = core::slice::from_raw_parts(tags.add(2).cast(), (words - 2) * 4);
                let end = text.iter().position(|&b| b == 0).unwrap_or(text.len());
                return core::str::from_utf8(&text[..end]).unwrap_or_default();
            }
            tags = tags.add(words);
        }
    }
}
