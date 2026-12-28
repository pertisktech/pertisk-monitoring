use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-env-changed=PERTISK_BUILD_VERSION");
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let root = manifest.join("../..");

    let explicit = env::var("PERTISK_BUILD_VERSION")
        .ok()
        .filter(|value| !value.trim().is_empty());

    let version = explicit
        .or_else(|| {
            let script = root.join("scripts/version.py");
            if !script.is_file() {
                return None;
            }
            println!("cargo:rerun-if-changed={}", script.display());
            for name in ["HEAD", "refs/tags", "packed-refs"] {
                if let Ok(output) = Command::new("git")
                    .arg("-C")
                    .arg(&root)
                    .args(["rev-parse", "--git-path", name])
                    .output()
                {
                    if output.status.success() {
                        let path = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
                        let path = if path.is_absolute() {
                            path
                        } else {
                            root.join(path)
                        };
                        watch(&path);
                    }
                }
            }
            let output = Command::new("python3").arg(script).output().ok()?;
            if !output.status.success() {
                return None;
            }
            let value = String::from_utf8(output.stdout).ok()?.trim().to_string();
            (!value.is_empty()).then_some(value)
        })
        .unwrap_or_else(|| env::var("CARGO_PKG_VERSION").unwrap());

    let version = version.trim();
    let version = version.strip_prefix('v').unwrap_or(version);
    println!("cargo:rustc-env=PERTISK_VERSION={version}");
}

fn watch(path: &Path) {
    if path.exists() {
        println!("cargo:rerun-if-changed={}", path.display());
    }
}
