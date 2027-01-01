#![cfg(feature = "desktop")]
//! Backward-compatibility conformance tests for the desktop `rustidian` binary CLI flags
//! (`docs/specs/SURFACE_PARITY.md` §6.3, `DIFF-GC-15`).
//!
//! Spawns the real compiled `rustidian` binary (`CARGO_BIN_EXE_rustidian`) in a fully isolated
//! headless environment (no display, isolated `HOME`/`XDG_*`) against disposable copies of
//! `demo-vault/`.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};
use tempfile::{TempDir, tempdir};

const BIN: &str = env!("CARGO_BIN_EXE_rustidian");

struct IsolatedEnv {
    _root: TempDir,
    home: PathBuf,
    xdg_config: PathBuf,
    xdg_data: PathBuf,
    xdg_state: PathBuf,
}

impl IsolatedEnv {
    fn new() -> Self {
        let root = tempdir().expect("create isolated tempdir");
        let home = root.path().join("home");
        let xdg_config = root.path().join("config");
        let xdg_data = root.path().join("data");
        let xdg_state = root.path().join("state");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&xdg_config).unwrap();
        fs::create_dir_all(&xdg_data).unwrap();
        fs::create_dir_all(&xdg_state).unwrap();
        Self {
            _root: root,
            home,
            xdg_config,
            xdg_data,
            xdg_state,
        }
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(BIN)
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("HOME", &self.home)
            .env("XDG_CONFIG_HOME", &self.xdg_config)
            .env("XDG_DATA_HOME", &self.xdg_data)
            .env("XDG_STATE_HOME", &self.xdg_state)
            .args(args)
            .output()
            .expect("spawn rustidian desktop binary")
    }
}

fn demo_vault_source() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("demo-vault")
}

fn copy_dir_recursive(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).expect("create destination directory");
    for entry in fs::read_dir(src).expect("read source directory") {
        let entry = entry.expect("dir entry");
        let ty = entry.file_type().expect("file type");
        let dest = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_recursive(&entry.path(), &dest);
        } else if ty.is_file() {
            fs::copy(entry.path(), dest).expect("copy file");
        }
    }
}

fn snapshot_tree(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(base: &Path, cur: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for entry in fs::read_dir(cur).expect("read dir") {
            let entry = entry.expect("entry");
            let path = entry.path();
            let rel = path.strip_prefix(base).unwrap().to_path_buf();
            if entry.file_type().unwrap().is_dir() {
                walk(base, &path, out);
            } else {
                out.insert(rel, fs::read(&path).expect("read file bytes"));
            }
        }
    }
    let mut map = BTreeMap::new();
    walk(root, root, &mut map);
    map
}

#[test]
fn version_flags_are_backward_compatible() {
    let env = IsolatedEnv::new();
    let expected = format!("Rustidian {}\n", env!("CARGO_PKG_VERSION"));

    for flag in ["--version", "-V"] {
        let out = env.run(&[flag]);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{flag} failed: stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            out.stderr.is_empty(),
            "{flag} should not write to stderr, got: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(String::from_utf8(out.stdout).unwrap(), expected);
    }
}

#[test]
fn help_flags_are_backward_compatible() {
    let env = IsolatedEnv::new();
    let long = env.run(&["--help"]);
    let short = env.run(&["-h"]);

    assert_eq!(long.status.code(), Some(0));
    assert_eq!(short.status.code(), Some(0));
    assert_eq!(
        long.stdout, short.stdout,
        "--help and -h output must be byte-identical"
    );

    let text = String::from_utf8(long.stdout).unwrap();
    assert!(
        text.contains("Usage: rustidian [VAULT_FOLDER | FILE]"),
        "missing main usage line in --help:\n{text}"
    );
    assert!(
        text.contains("rustidian --check-vault VAULT_FOLDER"),
        "missing --check-vault usage in --help:\n{text}"
    );
    assert!(
        text.contains("rustidian --install-plugin PACKAGE_FOLDER"),
        "missing --install-plugin usage in --help:\n{text}"
    );
    assert!(
        text.contains("RUSTIDIAN_DEFAULT_VAULT"),
        "missing RUSTIDIAN_DEFAULT_VAULT documentation in --help:\n{text}"
    );
}

#[test]
fn check_vault_indexes_disposable_demo_vault_without_mutating_it() {
    let env = IsolatedEnv::new();
    let tmp = tempdir().expect("create temp vault root");
    let vault_copy = tmp.path().join("demo-vault-copy");
    copy_dir_recursive(&demo_vault_source(), &vault_copy);

    let before = snapshot_tree(&vault_copy);
    assert!(!before.is_empty(), "demo-vault copy must contain notes");

    let out = env.run(&["--check-vault", vault_copy.to_str().unwrap()]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "--check-vault failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(
        stdout.starts_with("vault="),
        "expected vault= summary line, got: {stdout:?}"
    );
    assert!(
        stdout.contains("notes=") && stdout.contains("index_us=") && stdout.contains("warnings="),
        "expected notes=/index_us=/warnings= fields, got: {stdout:?}"
    );

    let notes_count: usize = stdout
        .split_whitespace()
        .find_map(|tok| tok.strip_prefix("notes="))
        .expect("notes= field present")
        .parse()
        .expect("notes= is integer");
    assert!(
        notes_count > 0,
        "demo-vault must report at least one indexed note, got {notes_count}"
    );

    let after = snapshot_tree(&vault_copy);
    assert_eq!(
        before, after,
        "--check-vault must never modify or create files inside the vault"
    );
}

#[test]
fn check_vault_rejects_missing_arg_and_nonexistent_vault() {
    let env = IsolatedEnv::new();

    // Missing vault folder argument -> exit code 2
    let no_arg = env.run(&["--check-vault"]);
    assert_eq!(
        no_arg.status.code(),
        Some(2),
        "expected exit code 2 for bare --check-vault, got {:?}",
        no_arg.status.code()
    );
    assert!(
        !no_arg.stderr.is_empty(),
        "bare --check-vault must print an error message to stderr"
    );

    // Nonexistent vault path -> exit code 1 and must not create directory
    let tmp = tempdir().unwrap();
    let missing = tmp.path().join("definitely-missing-vault");
    let out = env.run(&["--check-vault", missing.to_str().unwrap()]);
    assert_eq!(
        out.status.code(),
        Some(1),
        "expected exit code 1 for nonexistent vault, got {:?}",
        out.status.code()
    );
    assert!(
        !out.stderr.is_empty(),
        "nonexistent --check-vault must explain the failure on stderr"
    );
    assert!(
        !missing.exists(),
        "--check-vault must not create a missing directory"
    );
}

#[test]
fn install_plugin_rejects_missing_arg_and_invalid_directory() {
    let env = IsolatedEnv::new();

    // Missing package directory argument -> exit code 1
    let no_arg = env.run(&["--install-plugin"]);
    assert_eq!(
        no_arg.status.code(),
        Some(1),
        "expected exit code 1 for bare --install-plugin, got {:?}",
        no_arg.status.code()
    );
    assert!(!no_arg.stderr.is_empty());

    // Empty/invalid directory (no plugin manifest) -> exit code 1
    let invalid_dir = tempdir().unwrap();
    let bad_dir = env.run(&["--install-plugin", invalid_dir.path().to_str().unwrap()]);
    assert_eq!(
        bad_dir.status.code(),
        Some(1),
        "expected exit code 1 for invalid plugin dir, got {:?}",
        bad_dir.status.code()
    );
    assert!(!bad_dir.stderr.is_empty());

    // Nonexistent directory -> exit code 1
    let missing_dir = invalid_dir.path().join("no-such-plugin-package");
    let missing = env.run(&["--install-plugin", missing_dir.to_str().unwrap()]);
    assert_eq!(
        missing.status.code(),
        Some(1),
        "expected exit code 1 for nonexistent plugin dir, got {:?}",
        missing.status.code()
    );
    assert!(!missing.stderr.is_empty());
}
