//! Kernel port maintenance.
//!
//! The port is kept in the repository as:
//!
//! - `kernel/patches/NNNN-<feature>.patch`: changes to files that exist in
//!   Linux v7.3.10, one patch per feature, applied in name order with
//!   `patch -p1`;
//! - `kernel/files/`: files the port adds, at their kernel-tree paths;
//! - `kernel/configs/`: the defconfigs (they belong in `arch/arm/configs/`).
//!
//! `kernel-sync` updates all three from a git checkout of v7.3.10 whose
//! working tree holds the port.  The build itself is the Nix derivation in
//! `nix/kernel.nix`; `docs/src/content/docs/dev-guide/kernel.md` says how to
//! get a tree to edit.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::{Result, repo_root};

const CONFIG_DIR: &str = "arch/arm/configs/";

/// Runs git in `tree`, with `index` as its index file if given.
fn git(tree: &Path, index: Option<&Path>, args: &[&dyn AsRef<OsStr>]) -> Result<Vec<u8>> {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(tree)
        .args(["-c", "core.quotepath=off"])
        .args(args.iter().map(|a| a.as_ref()))
        .stderr(Stdio::inherit());
    if let Some(index) = index {
        cmd.env("GIT_INDEX_FILE", index);
    }
    let out = cmd.output()?;
    if !out.status.success() {
        let args: Vec<_> = args.iter().map(|a| a.as_ref().to_string_lossy()).collect();
        return Err(format!("git {} failed: {}", args.join(" "), out.status).into());
    }
    Ok(out.stdout)
}

fn lines(bytes: &[u8]) -> Result<Vec<String>> {
    Ok(std::str::from_utf8(bytes)?
        .lines()
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect())
}

fn nul_fields(bytes: &[u8]) -> Result<Vec<&str>> {
    Ok(std::str::from_utf8(bytes)?
        .split('\0')
        .filter(|f| !f.is_empty())
        .collect())
}

fn kernel_dir() -> PathBuf {
    repo_root().join("kernel")
}

#[derive(Debug, clap::Args)]
pub struct KernelSync {
    /// The kernel working tree
    tree: PathBuf,
    /// The patch to write the tree's new changes to, such as
    /// 0037-drm-st7571-contrast: a new patch numbered after the last one, or
    /// an existing patch to amend.  Required only when the tree has changes
    /// beyond the existing patches.
    patch: Option<String>,
}

fn remove_dir_if_exists(p: &Path) -> Result<()> {
    match fs::remove_dir_all(p) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

fn copy_file(from: &Path, to: &Path) -> Result<()> {
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::copy(from, to).map_err(|e| format!("copy {} -> {}: {e}", from.display(), to.display()))?;
    Ok(())
}

/// A git index file in the system temp directory, removed on drop.
struct TempIndex(PathBuf);

impl TempIndex {
    fn new(tag: &str) -> Self {
        let name = format!("xtask-kernel-sync-{}-{tag}.index", std::process::id());
        Self(std::env::temp_dir().join(name))
    }
}

impl Drop for TempIndex {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn apply(tree: &Path, index: &Path, dir: &Path, patches: &[String]) -> Result<()> {
    for p in patches {
        let path = dir.join(p);
        git(
            tree,
            Some(index),
            &[&"apply", &"--cached", &"--whitespace=nowarn", &path],
        )
        .map_err(|e| format!("{p}: {e}"))?;
    }
    Ok(())
}

/// The paths that a patch changes.
fn touched(tree: &Path, patch: &Path) -> Result<BTreeSet<String>> {
    let out = git(tree, None, &[&"apply", &"--numstat", &"-z", &patch])?;
    // Each record is "<added>\t<deleted>\t<path>".
    nul_fields(&out)?
        .into_iter()
        .map(|r| match r.splitn(3, '\t').nth(2) {
            Some(path) => Ok(path.to_string()),
            None => Err(format!("{}: bad numstat record {r:?}", patch.display()).into()),
        })
        .collect()
}

/// The text of a patch before its first diff, such as a commit message.
fn header(text: &[u8]) -> &[u8] {
    let mut end = 0;
    for line in text.split_inclusive(|&b| b == b'\n') {
        if line.starts_with(b"diff --git ") || line.starts_with(b"--- ") {
            break;
        }
        end += line.len();
    }
    &text[..end]
}

fn number(patch: &str) -> Option<u32> {
    patch.get(..4)?.parse().ok()
}

fn check_new_name(name: &str, patches: &[String]) -> Result<()> {
    let valid = name.len() > 5
        && name.as_bytes()[..4].iter().all(u8::is_ascii_digit)
        && name.as_bytes()[4] == b'-'
        && name[5..]
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
    if !valid {
        return Err(format!(
            "{name}: a new patch is named by four digits, a dash, and a name, such as 0037-drm-st7571-contrast"
        )
        .into());
    }
    if let Some(last) = patches.iter().max_by_key(|p| number(p))
        && number(name) <= number(last)
    {
        return Err(format!("{name}: a new patch must be numbered after {last}").into());
    }
    Ok(())
}

/// Writes the tree's changes beyond the existing patches to `name`, a new
/// patch or one to amend.  Leaves every other patch as it is.
fn sync_patches(tree: &Path, dir: &Path, name: Option<&str>) -> Result<()> {
    let mut patches = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let file = entry.file_name().to_string_lossy().into_owned();
        if entry.file_type()?.is_file() && file.ends_with(".patch") {
            patches.push(file);
        }
    }
    patches.sort();

    let name = name.map(|n| n.strip_suffix(".patch").unwrap_or(n));
    let target = name.map(|n| format!("{n}.patch"));
    let amend = target
        .as_ref()
        .and_then(|t| patches.iter().position(|p| p == t));
    if let (Some(n), None) = (name, amend) {
        check_new_name(n, &patches)?;
    }

    // v7.3.10 with the patches before the target, then with all of them.
    let split = amend.unwrap_or(patches.len());
    let before = TempIndex::new("before");
    // Starting from the tree's index keeps its stat data, so git need not
    // hash every file of the tree to compare it with the working tree.
    let index = String::from_utf8(git(tree, None, &[&"rev-parse", &"--git-path", &"index"])?)?;
    fs::copy(tree.join(index.trim_end()), &before.0)?;
    git(tree, Some(&before.0), &[&"read-tree", &"-m", &"HEAD"])?;
    apply(tree, &before.0, dir, &patches[..split])?;
    let all = TempIndex::new("all");
    fs::copy(&before.0, &all.0)?;
    apply(tree, &all.0, dir, &patches[split..])?;

    let changed: BTreeSet<String> = nul_fields(&git(
        tree,
        Some(&all.0),
        &[&"diff", &"--name-only", &"-z", &"--no-renames"],
    )?)?
    .into_iter()
    .map(str::to_string)
    .collect();
    for path in &changed {
        if !tree.join(path).exists() {
            return Err(
                format!("{path} is deleted in the tree; deletions are not supported").into(),
            );
        }
    }

    let Some(target) = target else {
        if changed.is_empty() {
            println!("patches/: no changes beyond the existing patches");
            return Ok(());
        }
        let list: Vec<_> = changed.iter().map(String::as_str).collect();
        return Err(format!(
            "the tree changes {} beyond the existing patches; name a patch to write them to",
            list.join(", ")
        )
        .into());
    };
    let path = dir.join(&target);
    let (mut out, paths) = match amend {
        Some(i) => {
            let mut paths = touched(tree, &path)?;
            paths.extend(changed);
            for later in &patches[i + 1..] {
                if let Some(p) = touched(tree, &dir.join(later))?.intersection(&paths).next() {
                    return Err(format!(
                        "cannot amend {target}: {later}, a later patch, also changes {p}"
                    )
                    .into());
                }
            }
            (header(&fs::read(&path)?).to_vec(), paths)
        }
        None if changed.is_empty() => {
            println!("patches/: no changes beyond the existing patches; {target} not written");
            return Ok(());
        }
        None => (Vec::new(), changed),
    };

    let mut cmd: Vec<&dyn AsRef<OsStr>> = vec![
        &"diff",
        &"--no-color",
        &"--no-ext-diff",
        &"--no-renames",
        &"--full-index",
        &"--",
    ];
    cmd.extend(paths.iter().map(|p| p as &dyn AsRef<OsStr>));
    let diff = git(tree, Some(&before.0), &cmd)?;
    if diff.is_empty() {
        return Err(format!("{target} would be empty; delete it instead").into());
    }
    out.extend(diff);
    fs::write(&path, out)?;
    println!("patches/{target}: {} file(s)", paths.len());
    Ok(())
}

pub fn sync(args: KernelSync) -> Result<()> {
    let tree = args.tree.as_path();
    let kdir = kernel_dir();

    sync_patches(tree, &kdir.join("patches"), args.patch.as_deref())?;

    // New files; the defconfigs go to kernel/configs.
    let added = lines(&git(
        tree,
        None,
        &[&"ls-files", &"--others", &"--exclude-standard"],
    )?)?;
    let files_dir = kdir.join("files");
    let configs_dir = kdir.join("configs");
    remove_dir_if_exists(&files_dir)?;
    remove_dir_if_exists(&configs_dir)?;
    let (mut nfiles, mut nconfigs) = (0, 0);
    for path in &added {
        let dest = match path.strip_prefix(CONFIG_DIR) {
            Some(name) => {
                nconfigs += 1;
                configs_dir.join(name)
            }
            None => {
                nfiles += 1;
                files_dir.join(path)
            }
        };
        copy_file(&tree.join(path), &dest)?;
    }
    println!("files/: {nfiles} file(s); configs/: {nconfigs} file(s)");
    Ok(())
}
