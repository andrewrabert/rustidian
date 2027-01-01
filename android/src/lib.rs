#[cfg(target_os = "android")]
include!(concat!(env!("OUT_DIR"), "/demo_vault_files.rs"));

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub fn android_main(app: android_activity::AndroidApp) {
    if let Err(error) = rustidian::android_host::run(app, DEMO_VAULT_FILES) {
        eprintln!("Rustidian exited with error: {error}");
    }
}
