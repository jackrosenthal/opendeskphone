//! The programs that hold files of a file system.  Stock detaches its mounts
//! lazily, so these programs can write until they end.

use std::collections::HashSet;
use std::fs;
use std::os::linux::fs::MetadataExt;
use std::path::Path;

/// Stops the programs that hold files on the device `dev`.  This program and
/// the ones that started it stay, since stock's updater restarts the phone.
/// Returns the ones that stay.
pub fn stop(dev: u64) -> Vec<String> {
    let keep = ancestors();
    let mut stay = Vec::new();
    for pid in pids().filter(|&pid| holds(pid, dev)) {
        let name = fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
        let name = format!("{} ({pid})", name.trim());
        if keep.contains(&pid) {
            stay.push(name);
            continue;
        }
        log::info!("stopping {name}, which holds files");
        // SAFETY: kill has no memory effects here.
        unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
    }
    stay
}

fn pids() -> impl Iterator<Item = u32> {
    let entries = fs::read_dir("/proc").into_iter().flatten().flatten();
    entries.filter_map(|entry| entry.file_name().to_str()?.parse().ok())
}

/// This process, its parent, and so on, and always process 1.
fn ancestors() -> HashSet<u32> {
    let mut found = HashSet::from([1]);
    let mut next = Some(std::process::id());
    while let Some(pid) = next.filter(|&pid| pid != 0 && found.insert(pid)) {
        next = fs::read_to_string(format!("/proc/{pid}/status"))
            .ok()
            .and_then(|status| status.lines().find_map(parent));
    }
    found
}

fn parent(line: &str) -> Option<u32> {
    line.strip_prefix("PPid:")?.trim().parse().ok()
}

fn holds(pid: u32, dev: u64) -> bool {
    let dir = Path::new("/proc").join(pid.to_string());
    let on_dev = |path: &Path| fs::metadata(path).is_ok_and(|file| file.st_dev() == dev);
    if ["cwd", "root"].iter().any(|link| on_dev(&dir.join(link))) {
        return true;
    }
    let files = fs::read_dir(dir.join("fd")).into_iter().flatten().flatten();
    if files.into_iter().any(|file| on_dev(&file.path())) {
        return true;
    }
    let dev = format!("{:02x}:{:02x}", libc::major(dev), libc::minor(dev));
    // Mapped files include the program and its libraries.
    fs::read(dir.join("maps")).is_ok_and(|maps| {
        String::from_utf8_lossy(&maps)
            .lines()
            .any(|line| line.split_whitespace().nth(3) == Some(dev.as_str()))
    })
}
