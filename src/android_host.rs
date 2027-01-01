//! Android `NativeActivity` entry point for Rustidian.
use android_activity::AndroidApp;
use eframe::egui::epaint::MarginF32;
use jni::{
    JavaVM, jni_sig, jni_str,
    objects::{JObject, JValue},
};
use std::{
    ffi::CString,
    fs,
    io::{self, Read as _},
    path::{Component, Path, PathBuf},
    time::Instant,
};

/// Queries the Android activity's window insets so Rustidian's UI stays clear
/// of the display cutout, system bars, and soft keyboard.
pub(crate) struct Screen(pub AndroidApp);

impl Screen {
    /// Physical-pixel insets reserved by the system bars, display cutout, and
    /// soft keyboard on each edge of the window.
    pub fn safe_area_insets(&self) -> Result<MarginF32, jni::errors::Error> {
        // SAFETY: `AndroidApp::vm_as_ptr` returns the process `JavaVM` pointer,
        // which stays valid for the lifetime of the Android process.
        let vm = unsafe { JavaVM::from_raw(self.0.vm_as_ptr().cast()) };
        vm.attach_current_thread(|env| {
            // SAFETY: `AndroidApp::activity_as_ptr` returns the live Activity
            // global reference owned by `AndroidApp`; `JObject` does not delete it.
            let activity = unsafe { JObject::from_raw(env, self.0.activity_as_ptr().cast()) };
            let window = env
                .call_method(
                    &activity,
                    jni_str!("getWindow"),
                    jni_sig!("()Landroid/view/Window;"),
                    &[],
                )?
                .l()?;
            if window.is_null() {
                return Ok(MarginF32::default());
            }
            let view = env
                .call_method(
                    &window,
                    jni_str!("getDecorView"),
                    jni_sig!("()Landroid/view/View;"),
                    &[],
                )?
                .l()?;
            if view.is_null() {
                return Ok(MarginF32::default());
            }
            let insets = env
                .call_method(
                    &view,
                    jni_str!("getRootWindowInsets"),
                    jni_sig!("()Landroid/view/WindowInsets;"),
                    &[],
                )?
                .l()?;
            if insets.is_null() {
                return Ok(MarginF32::default());
            }
            let sdk_int = env
                .get_static_field(
                    jni_str!("android/os/Build$VERSION"),
                    jni_str!("SDK_INT"),
                    jni_sig!("I"),
                )?
                .i()?;
            if sdk_int >= 30 {
                let system_bars = env
                    .call_static_method(
                        jni_str!("android/view/WindowInsets$Type"),
                        jni_str!("systemBars"),
                        jni_sig!("()I"),
                        &[],
                    )?
                    .i()?;
                let cutout = env
                    .call_static_method(
                        jni_str!("android/view/WindowInsets$Type"),
                        jni_str!("displayCutout"),
                        jni_sig!("()I"),
                        &[],
                    )?
                    .i()?;
                let ime = env
                    .call_static_method(
                        jni_str!("android/view/WindowInsets$Type"),
                        jni_str!("ime"),
                        jni_sig!("()I"),
                        &[],
                    )?
                    .i()?;
                let rect = env
                    .call_method(
                        &insets,
                        jni_str!("getInsets"),
                        jni_sig!("(I)Landroid/graphics/Insets;"),
                        &[JValue::Int(system_bars | cutout | ime)],
                    )?
                    .l()?;
                if rect.is_null() {
                    return Ok(MarginF32::default());
                }
                let left = env.get_field(&rect, jni_str!("left"), jni_sig!("I"))?.i()?;
                let right = env
                    .get_field(&rect, jni_str!("right"), jni_sig!("I"))?
                    .i()?;
                let top = env.get_field(&rect, jni_str!("top"), jni_sig!("I"))?.i()?;
                let bottom = env
                    .get_field(&rect, jni_str!("bottom"), jni_sig!("I"))?
                    .i()?;
                return Ok(MarginF32 {
                    left: left.max(0) as f32,
                    right: right.max(0) as f32,
                    top: top.max(0) as f32,
                    bottom: bottom.max(0) as f32,
                });
            }

            let mut left = env
                .call_method(
                    &insets,
                    jni_str!("getSystemWindowInsetLeft"),
                    jni_sig!("()I"),
                    &[],
                )?
                .i()?;
            let mut right = env
                .call_method(
                    &insets,
                    jni_str!("getSystemWindowInsetRight"),
                    jni_sig!("()I"),
                    &[],
                )?
                .i()?;
            let mut top = env
                .call_method(
                    &insets,
                    jni_str!("getSystemWindowInsetTop"),
                    jni_sig!("()I"),
                    &[],
                )?
                .i()?;
            let mut bottom = env
                .call_method(
                    &insets,
                    jni_str!("getSystemWindowInsetBottom"),
                    jni_sig!("()I"),
                    &[],
                )?
                .i()?;

            if sdk_int >= 28 {
                let cutout = env
                    .call_method(
                        &insets,
                        jni_str!("getDisplayCutout"),
                        jni_sig!("()Landroid/view/DisplayCutout;"),
                        &[],
                    )?
                    .l()?;
                if !cutout.is_null() {
                    left = left.max(
                        env.call_method(
                            &cutout,
                            jni_str!("getSafeInsetLeft"),
                            jni_sig!("()I"),
                            &[],
                        )?
                        .i()?,
                    );
                    right = right.max(
                        env.call_method(
                            &cutout,
                            jni_str!("getSafeInsetRight"),
                            jni_sig!("()I"),
                            &[],
                        )?
                        .i()?,
                    );
                    top = top.max(
                        env.call_method(
                            &cutout,
                            jni_str!("getSafeInsetTop"),
                            jni_sig!("()I"),
                            &[],
                        )?
                        .i()?,
                    );
                    bottom = bottom.max(
                        env.call_method(
                            &cutout,
                            jni_str!("getSafeInsetBottom"),
                            jni_sig!("()I"),
                            &[],
                        )?
                        .i()?,
                    );
                }
            }

            Ok(MarginF32 {
                left: left.max(0) as f32,
                right: right.max(0) as f32,
                top: top.max(0) as f32,
                bottom: bottom.max(0) as f32,
            })
        })
    }
}

/// Prepare Android storage directories, unpack the bundled demo vault on first
/// launch, and start `eframe` with `NotesApp`.
pub fn run(app: AndroidApp, demo_files: &[&str]) -> eframe::Result {
    crate::phase_log::mark("process_start");
    let started = Instant::now();
    let internal = app
        .internal_data_path()
        .unwrap_or_else(|| PathBuf::from("/data/local/tmp/rustidian"));
    let data_dir = internal.join("data");
    let state_dir = internal.join("state");
    let config_dir = internal.join("config");
    let _ = fs::create_dir_all(&data_dir);
    let _ = fs::create_dir_all(&state_dir);
    let _ = fs::create_dir_all(&config_dir);

    // SAFETY: runs at the start of `android_main` before any Rustidian worker
    // threads are spawned.
    unsafe {
        std::env::set_var("HOME", &internal);
        std::env::set_var("XDG_DATA_HOME", &data_dir);
        std::env::set_var("XDG_STATE_HOME", &state_dir);
        std::env::set_var("XDG_CONFIG_HOME", &config_dir);
    }

    let vault_base = app.external_data_path().unwrap_or_else(|| internal.clone());
    let default_vault = crate::vaults::default_vault();
    let remembered = crate::vaults::last_opened();
    let root = crate::vaults::startup_vault(
        default_vault.as_deref(),
        remembered.as_ref().map(|(root, _)| root.as_path()),
        || match unpack_demo_vault(&app, &vault_base, demo_files) {
            Ok(path) => Some(path),
            Err(error) => {
                eprintln!("Cannot prepare the bundled demo vault: {error}");
                let fallback = vault_base.join("vault");
                let _ = fs::create_dir_all(&fallback);
                Some(fallback)
            }
        },
    )
    .unwrap_or_else(|| {
        let fallback = vault_base.join("vault");
        let _ = fs::create_dir_all(&fallback);
        fallback
    });
    let startup_document = remembered
        .as_ref()
        .filter(|(remembered_root, _)| *remembered_root == root)
        .and_then(|(_, page)| page.clone());

    let screen = Screen(app.clone());
    let options = eframe::NativeOptions {
        android_app: Some(app),
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };
    crate::phase_log::mark("run_native_start");
    eframe::run_native(
        crate::APP_NAME,
        options,
        Box::new(move |cc| {
            crate::phase_log::mark("creation_closure");
            let mut notes_app =
                crate::app::NotesApp::new(cc, &root, started, startup_document, None, false);
            notes_app.android_screen = Some(screen);
            Ok(Box::new(notes_app))
        }),
    )
}

fn unpack_demo_vault(
    app: &AndroidApp,
    vault_base: &Path,
    demo_files: &[&str],
) -> io::Result<PathBuf> {
    let destination = vault_base.join("demo-vault");
    if destination.is_dir() {
        return Ok(destination);
    }
    fs::create_dir_all(vault_base)?;
    let staging = tempfile::tempdir_in(vault_base)?;
    let assets = app.asset_manager();
    for relative in demo_files {
        let rel_path = Path::new(relative);
        if rel_path.as_os_str().is_empty()
            || rel_path
                .components()
                .any(|part| !matches!(part, Component::Normal(_)))
        {
            continue;
        }
        let c_name = CString::new(*relative)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        let Some(mut asset) = assets.open(&c_name) else {
            continue;
        };
        let target = staging.path().join(rel_path);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut bytes = Vec::new();
        asset.read_to_end(&mut bytes)?;
        fs::write(&target, bytes)?;
    }
    match fs::rename(staging.path(), &destination) {
        Ok(()) => {
            let _ = staging.keep();
            Ok(destination)
        }
        Err(error) if destination.is_dir() => {
            let _ = error;
            Ok(destination)
        }
        Err(error) => Err(error),
    }
}
