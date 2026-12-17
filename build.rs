use std::{env, path::Path, process::Command};

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    out.status.success().then_some(())?;
    Some(String::from_utf8_lossy(&out.stdout).trim_end().to_owned())
}

// A missing input makes Cargo rerun on every build.
fn watch(path: &str) {
    if !path.contains(['\n', '\r']) && Path::new(path).is_file() {
        println!("cargo:rerun-if-changed={path}");
    }
}

fn checkout() -> Option<(String, bool)> {
    // Don't borrow an enclosing checkout's identity for an unpacked archive.
    if env::var("PROFILE").as_deref() != Ok("release") || !Path::new(".git").exists() {
        return None;
    }
    let dir = git(&["rev-parse", "--git-dir"])?;
    watch(&format!("{dir}/HEAD"));
    watch(&format!("{dir}/index"));
    let common = git(&["rev-parse", "--git-common-dir"])?;
    watch(&format!("{common}/reftable/tables.list"));
    if let Some(head) = git(&["symbolic-ref", "-q", "HEAD"]) {
        watch(&format!("{common}/{head}"));
        watch(&format!("{common}/packed-refs"));
        // Moving a packed branch creates a loose ref without rewriting packed-refs.
        watch(&format!("{dir}/logs/HEAD"));
    }
    // Unstaged edits leave both HEAD and the index untouched. Keep watching
    // deleted tracked files so restoring one also clears the dirty marker.
    for path in git(&["ls-files", "-z"])?.split_terminator('\0') {
        if !path.contains(['\n', '\r', '\u{fffd}']) {
            println!("cargo:rerun-if-changed={path}");
        }
    }
    let rev = git(&["rev-parse", "--short", "HEAD"])?;
    let changes = git(&["--no-optional-locks", "status", "--porcelain", "-uno"])?;
    Some((rev, !changes.is_empty()))
}

pub fn identity(
    explicit: Option<String>,
    checkout: impl FnOnce() -> Option<(String, bool)>,
) -> String {
    let version = env!("CARGO_PKG_VERSION");
    explicit.unwrap_or_else(|| match checkout() {
        None => version.to_owned(),
        Some((rev, dirty)) => format!("{version}+{rev}{}", if dirty { ".dirty" } else { "" }),
    })
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=SMIDDY_BUILD_ID");
    let id = identity(env::var("SMIDDY_BUILD_ID").ok(), checkout);
    println!("cargo:rustc-env=SMIDDY_BUILD_ID={id}");
}
