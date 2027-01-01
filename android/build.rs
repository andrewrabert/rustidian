use std::{
    env,
    fs::{self, File},
    io::{self, Write as _},
    path::{Path, PathBuf},
};

fn collect_files(root: &Path, dir: &Path, out: &mut Vec<String>) -> io::Result<()> {
    println!("cargo:rerun-if-changed={}", dir.display());
    let mut entries: Vec<_> = fs::read_dir(dir)?.collect::<io::Result<_>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        if path.is_dir() {
            collect_files(root, &path, out)?;
        } else if path.is_file() {
            println!("cargo:rerun-if-changed={}", path.display());
            let relative = path
                .strip_prefix(root)
                .expect("demo vault entry is inside demo vault")
                .to_string_lossy()
                .replace('\\', "/");
            out.push(relative);
        }
    }
    Ok(())
}

fn main() -> io::Result<()> {
    let manifest_dir =
        PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("Cargo sets CARGO_MANIFEST_DIR"));
    let demo_vault = manifest_dir.join("../demo-vault");
    let mut files = Vec::new();
    if demo_vault.is_dir() {
        collect_files(&demo_vault, &demo_vault, &mut files)?;
    }
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"));
    let mut generated = File::create(out_dir.join("demo_vault_files.rs"))?;
    writeln!(generated, "pub const DEMO_VAULT_FILES: &[&str] = &[")?;
    for file in files {
        writeln!(generated, "    {file:?},")?;
    }
    writeln!(generated, "];")?;
    Ok(())
}
