//! Black-box 3-target CLI conformance suite (`docs/specs/CLI_SURFACE.md` §5.2).
//!
//! Spawns the real compiled `rustidian-cli` binary against disposable copies of `demo-vault/`
//! with completely isolated XDG directories across:
//! - Target A: Mode 1 Local Embedded (`--local <dir>`)
//! - Target B: Mode 2 Local Daemon (`auth_mode = "none"`, loopback HTTP AND Unix domain socket `0600`)
//! - Target C: Mode 3 Authenticated Server (`auth_mode = "oauth2-embedded"`, PATs, RBAC, scopes, MCP stdio bridge)

use rustidian_client::conformance::{copy_dir_recursive, demo_vault_source_dir};
use rustidian_protocol::AuthMode;
use rustidian_server::{ServerConfig, spawn_test_server};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};
use tempfile::{TempDir, tempdir};

const BIN: &str = env!("CARGO_BIN_EXE_rustidian-cli");

struct CliEnv {
    _root: TempDir,
    home: PathBuf,
    xdg_config: PathBuf,
    xdg_data: PathBuf,
    xdg_state: PathBuf,
    base_args: Vec<String>,
    extra_env: BTreeMap<String, String>,
    cwd: Option<PathBuf>,
}

impl CliEnv {
    fn new(base_args: Vec<String>) -> Self {
        let root = tempdir().expect("create isolated XDG tempdir");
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
            base_args,
            extra_env: BTreeMap::new(),
            cwd: None,
        }
    }

    fn with_env(mut self, key: impl Into<String>, val: impl Into<String>) -> Self {
        self.extra_env.insert(key.into(), val.into());
        self
    }

    fn with_cwd(mut self, dir: PathBuf) -> Self {
        self.cwd = Some(dir);
        self
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(BIN);
        c.env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("HOME", &self.home)
            .env("XDG_CONFIG_HOME", &self.xdg_config)
            .env("XDG_DATA_HOME", &self.xdg_data)
            .env("XDG_STATE_HOME", &self.xdg_state)
            .env("NO_COLOR", "1");
        for (k, v) in &self.extra_env {
            c.env(k, v);
        }
        if let Some(ref dir) = self.cwd {
            c.current_dir(dir);
        }
        c.args(&self.base_args);
        c.args(args);
        c
    }

    fn run(&self, args: &[&str]) -> Output {
        self.cmd(args).output().expect("spawn rustidian-cli")
    }

    fn run_with_stdin(&self, args: &[&str], stdin_bytes: &[u8]) -> Output {
        let mut child = self
            .cmd(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn rustidian-cli with stdin");
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(stdin_bytes).expect("write stdin");
        }
        child.wait_with_output().expect("wait rustidian-cli")
    }

    fn run_ok_json(&self, args: &[&str]) -> Value {
        let mut full = args.to_vec();
        full.push("--json");
        let out = self.run(&full);
        assert_eq!(
            out.status.code(),
            Some(0),
            "expected exit 0 for {:?}\nstdout:\n{}\nstderr:\n{}",
            full,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "invalid JSON stdout for {:?} ({e}):\n{}",
                full,
                String::from_utf8_lossy(&out.stdout)
            )
        })
    }

    fn run_expect_code(&self, args: &[&str], expected_code: i32) -> Output {
        let out = self.run(args);
        assert_eq!(
            out.status.code(),
            Some(expected_code),
            "expected exit {expected_code} for {:?}, got {:?}\nstdout:\n{}\nstderr:\n{}",
            args,
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
        out
    }
}

/// Shared core conformance script run identically across Target A (Local),
/// Target B1 (Loopback HTTP Daemon), and Target B2 (Unix Domain Socket Daemon).
fn run_shared_core_matrix(env: &CliEnv) {
    // 1. Server health, capabilities, whoami
    let health = env.run_ok_json(&["server", "health"]);
    assert_eq!(health["status"], "ok");

    let caps = env.run_ok_json(&["server", "capabilities"]);
    assert_eq!(caps["api_version"], "v1");

    let whoami = env.run_ok_json(&["server", "whoami"]);
    assert_eq!(whoami["auth_mode"], "none");

    // 2. Vault info, status, tree, config
    let vinfo = env.run_ok_json(&["vault", "info"]);
    assert!(vinfo["note_count"].as_u64().unwrap() > 0);

    let vstatus = env.run_ok_json(&["vault", "status"]);
    assert!(vstatus["revision"].as_u64().is_some());

    let vtree = env.run_ok_json(&["vault", "tree"]);
    assert!(!vtree["notes"].as_array().unwrap().is_empty());

    let vcfg = env.run_ok_json(&["vault", "config"]);
    assert!(vcfg["vault_id"].as_str().is_some());

    // 3. Note CRUD + byte-exact CRLF stdin/stdout round-trip + CAS 412 -> exit 6
    let crlf_bytes =
        b"---\r\ntitle: CLI Test\r\nstatus: draft\r\n---\r\n# Heading One\r\nLine A\r\nLine B";
    let write_out = env.run_with_stdin(
        &[
            "note",
            "write",
            "CliTest/ByteExact.md",
            "-",
            "--if-not-exists",
            "--json",
        ],
        crlf_bytes,
    );
    assert_eq!(
        write_out.status.code(),
        Some(0),
        "note write failed: {}",
        String::from_utf8_lossy(&write_out.stderr)
    );
    let write_json: Value = serde_json::from_slice(&write_out.stdout).unwrap();
    let rev1 = write_json["revision"].as_str().unwrap().to_owned();

    // Byte-exact raw read preserves CRLF and lack of trailing newline!
    let raw_out = env.run(&["note", "read", "CliTest/ByteExact.md", "--raw"]);
    assert_eq!(raw_out.status.code(), Some(0));
    assert_eq!(raw_out.stdout, crlf_bytes);

    // Reject NUL bytes locally with exit code 2
    let nul_out = env.run_with_stdin(
        &["note", "write", "CliTest/BadNul.md", "-"],
        b"hello\0world",
    );
    assert_eq!(nul_out.status.code(), Some(2));

    // Reject invalid UTF-8 locally with exit code 2
    let bad_utf8_out = env.run_with_stdin(
        &["note", "write", "CliTest/BadUtf8.md", "-"],
        &[0xff, 0xfe, 0xfd],
    );
    assert_eq!(bad_utf8_out.status.code(), Some(2));

    // --if-not-exists on existing note -> exit 6
    let noclobber_out = env.run_with_stdin(
        &[
            "note",
            "write",
            "CliTest/ByteExact.md",
            "-",
            "--if-not-exists",
            "--json",
        ],
        b"nope",
    );
    assert_eq!(noclobber_out.status.code(), Some(6));
    let noclobber_err: Value = serde_json::from_slice(&noclobber_out.stderr)
        .expect("--json error must emit RFC 9457 JSON on stderr");
    assert_eq!(noclobber_err["code"], "revision_mismatch");

    // Stale --if-match -> exit 6
    let stale_out = env.run_with_stdin(
        &[
            "note",
            "write",
            "CliTest/ByteExact.md",
            "-",
            "--if-match",
            "sha256:0000000000000000",
            "--json",
        ],
        b"stale",
    );
    assert_eq!(stale_out.status.code(), Some(6));

    // Valid --if-match succeeds
    let updated_text = "---\ntitle: CLI Test\nstatus: draft\n---\n# Heading One\nHello world\n";
    let cas_ok = env.run_with_stdin(
        &[
            "note",
            "write",
            "CliTest/ByteExact.md",
            "-",
            "--if-match",
            &rev1,
            "--json",
        ],
        updated_text.as_bytes(),
    );
    assert_eq!(cas_ok.status.code(), Some(0));
    let cas_json: Value = serde_json::from_slice(&cas_ok.stdout).unwrap();
    let rev2 = cas_json["revision"].as_str().unwrap().to_owned();
    assert_ne!(rev1, rev2);

    // Conflict copy policy creates sibling conflict copy
    let copy_out = env.run_with_stdin(
        &[
            "note",
            "write",
            "CliTest/ByteExact.md",
            "-",
            "--if-match",
            &rev1,
            "--on-conflict",
            "copy",
            "--json",
        ],
        b"conflict copy body\n",
    );
    assert_eq!(copy_out.status.code(), Some(0));
    let copy_json: Value = serde_json::from_slice(&copy_out.stdout).unwrap();
    assert_eq!(copy_json["conflict_copy_of"], "CliTest/ByteExact.md");

    // 4. note patch + note append + outline + prop get/set/rm
    let hello_pos = updated_text.find("world").unwrap();
    let edit_arg = format!("{hello_pos}:{}:rustidian", hello_pos + 5);
    let patch_res = env.run_ok_json(&[
        "note",
        "patch",
        "CliTest/ByteExact.md",
        "--base-revision",
        &rev2,
        "--edit",
        &edit_arg,
    ]);
    assert_eq!(patch_res["applied_edits"], 1);

    let after_patch = env.run(&["note", "read", "CliTest/ByteExact.md", "--raw"]);
    assert!(String::from_utf8_lossy(&after_patch.stdout).contains("Hello rustidian"));

    let _appended = env.run_ok_json(&[
        "note",
        "append",
        "CliTest/ByteExact.md",
        "--content",
        "Appended line",
    ]);
    let after_append = env.run(&["note", "read", "CliTest/ByteExact.md", "--raw"]);
    assert!(String::from_utf8_lossy(&after_append.stdout).contains("Appended line"));

    let outline = env.run_ok_json(&["note", "outline", "CliTest/ByteExact.md"]);
    assert_eq!(outline["headings"][0]["title"], "Heading One");

    let _set_prop = env.run_ok_json(&[
        "note",
        "prop",
        "set",
        "CliTest/ByteExact.md",
        "status",
        "ready",
    ]);
    let prop_val = env.run_ok_json(&["note", "prop", "get", "CliTest/ByteExact.md", "status"]);
    assert_eq!(prop_val["value"], "ready");

    let _rm_prop = env.run_ok_json(&["note", "prop", "rm", "CliTest/ByteExact.md", "status"]);
    env.run_expect_code(
        &["note", "prop", "get", "CliTest/ByteExact.md", "status"],
        5,
    );

    // 5. folder create, entry rename (plan + yes), entry move, entry trash + trash list/restore
    let _folder = env.run_ok_json(&["folder", "create", "CliMoved"]);
    let _linked = env.run_ok_json(&[
        "note",
        "create",
        "CliTest/Linker.md",
        "--content",
        "See [[ByteExact]] for details.\n",
    ]);
    let plan = env.run_ok_json(&[
        "entry",
        "rename",
        "CliTest/ByteExact.md",
        "CliTest/ByteRenamed.md",
        "--update-links",
        "plan",
    ]);
    assert_eq!(plan["planned"], true);

    let renamed = env.run_ok_json(&[
        "entry",
        "rename",
        "CliTest/ByteExact.md",
        "CliTest/ByteRenamed.md",
        "--update-links",
        "yes",
    ]);
    assert_eq!(renamed["path"], "CliTest/ByteRenamed.md");

    let moved = env.run_ok_json(&[
        "entry",
        "move",
        "CliTest/ByteRenamed.md",
        "--to",
        "CliMoved",
        "--update-links",
        "yes",
    ]);
    assert_eq!(moved["moved"][0]["to"], "CliMoved/ByteRenamed.md");

    let trashed = env.run_ok_json(&["entry", "trash", "CliMoved/ByteRenamed.md"]);
    let trash_id = trashed["trash_id"].as_str().unwrap().to_owned();
    let tlist = env.run_ok_json(&["trash", "list"]);
    assert!(!tlist["items"].as_array().unwrap().is_empty());

    let restored = env.run_ok_json(&["trash", "restore", &trash_id]);
    assert_eq!(
        restored["restored_paths"][0]["restored_path"],
        "CliMoved/ByteRenamed.md"
    );

    // 6. Binary attachment with NUL bytes round-trip
    let bin_payload: Vec<u8> = vec![0x89, 0x50, 0x4E, 0x47, 0x00, 0x01, 0x02, 0xFF];
    let put_att = env.run_with_stdin(
        &[
            "attachment",
            "put",
            "CliAssets/test.bin",
            "-",
            "--mime",
            "application/octet-stream",
            "--json",
        ],
        &bin_payload,
    );
    assert_eq!(put_att.status.code(), Some(0));
    let dl_tmp = tempdir().unwrap();
    let dl_path = dl_tmp.path().join("out.bin");
    let dl_out = env.run(&[
        "attachment",
        "get",
        "CliAssets/test.bin",
        "-o",
        dl_path.to_str().unwrap(),
    ]);
    assert_eq!(dl_out.status.code(), Some(0));
    assert_eq!(fs::read(&dl_path).unwrap(), bin_payload);

    // 7. Search (files, query, dataview, resolve-link) & Graph (global, local, facets)
    let sfiles = env.run_ok_json(&["search", "files", "Home"]);
    assert!(!sfiles["matches"].as_array().unwrap().is_empty());

    let squery = env.run_ok_json(&["search", "query", "Rustidian"]);
    assert!(squery["total_matches"].as_u64().unwrap() > 0);

    let dv = env.run_ok_json(&["search", "dataview", "TABLE title FROM \"CliMoved\""]);
    assert_eq!(dv["status"], "table");

    let resolved = env.run_ok_json(&["search", "resolve-link", "Home.md", "Home"]);
    assert_eq!(resolved["resolved"], true);

    let gglobal = env.run_ok_json(&["graph", "global"]);
    assert!(!gglobal["nodes"].as_array().unwrap().is_empty());

    let glocal = env.run_ok_json(&["graph", "local", "Home.md", "--depth", "1"]);
    assert!(!glocal["nodes"].as_array().unwrap().is_empty());

    let _facets = env.run_ok_json(&["graph", "facets"]);

    // 8. Note aids (daily, periodic, unique, random, template, home)
    let daily = env.run_ok_json(&["daily", "open", "--date", "2026-05-01"]);
    assert!(daily["note"]["path"].as_str().is_some());

    // Enable weekly periodic notes + templates folder via `vault-settings set --patch-json -`
    let _tpl = env.run_ok_json(&[
        "note",
        "create",
        "Templates/Meeting.md",
        "--content",
        "# {{title}}\nDate: {{date}}\n",
    ]);
    let mut cur_settings = env.run_ok_json(&["vault-settings", "get"]);
    cur_settings["note_aids"]["periodic"]["weekly"]["enabled"] = json!(true);
    cur_settings["note_aids"]["periodic"]["weekly"]["format"] = json!("YYYY-[W]WW");
    cur_settings["note_aids"]["templates"]["folder"] = json!("Templates");
    let patch_body =
        serde_json::to_vec(&json!({ "note_aids": cur_settings["note_aids"] })).unwrap();
    let enable_weekly = env.run_with_stdin(
        &["vault-settings", "set", "--patch-json", "-", "--json"],
        &patch_body,
    );
    assert_eq!(enable_weekly.status.code(), Some(0));

    let weekly = env.run_ok_json(&["periodic", "weekly", "--date", "2026-05-01"]);
    assert!(weekly["note"]["path"].as_str().is_some());

    let uniq = env.run_ok_json(&["unique", "create", "--title", "Scratch", "--link-only"]);
    assert!(uniq["wikilink"].as_str().unwrap().starts_with("[["));

    let rand = env.run_ok_json(&["random"]);
    assert!(rand["path"].as_str().is_some());

    let tmpls = env.run_ok_json(&["template", "list"]);
    assert!(!tmpls["items"].as_array().unwrap().is_empty());

    let rendered = env.run_ok_json(&[
        "template",
        "render",
        "Templates/Meeting.md",
        "--title",
        "Standup",
    ]);
    assert!(rendered["rendered"].as_str().unwrap().contains("# Standup"));

    let _home_set = env.run_ok_json(&["home", "set", "Home.md"]);
    let home_get = env.run_ok_json(&["home", "get"]);
    assert_eq!(home_get["target"]["path"], "Home.md");

    // 9. Vault metadata (bookmark, explorer-order, workspace, table-layouts, vault-settings) & prefs
    let bms = env.run_ok_json(&["bookmark", "add", "Home.md", "--title", "Start"]);
    assert_eq!(bms["items"][0]["path"], "Home.md");
    let _bms_rm = env.run_ok_json(&["bookmark", "rm", "0"]);

    let _vs = env.run_ok_json(&["vault-settings", "get"]);
    let _vs_set = env.run_ok_json(&["vault-settings", "set", "--always-update-links", "true"]);

    let ws_json = r#"{"tabs":[{"path":"Home.md","view":"live_preview","editing_view":"live_preview","pinned":false}],"active":0,"left":true,"right":false,"left_width":240.0,"right_width":240.0,"right_tab":0}"#;
    let ws_save = env.run_with_stdin(
        &["workspace", "save", "default", "-", "--activate", "--json"],
        ws_json.as_bytes(),
    );
    assert_eq!(ws_save.status.code(), Some(0));
    let ws_list = env.run_ok_json(&["workspace", "list"]);
    assert_eq!(ws_list["active_name"], "default");
    let _ws_rm = env.run_ok_json(&["workspace", "rm", "default"]);

    let prefs = env.run_ok_json(&["prefs", "set", "--appearance", "dark", "--font-size", "15"]);
    assert_eq!(prefs["preferences"]["appearance"], "dark");

    let css_set = env.run_with_stdin(
        &["prefs", "theme-css", "set", "-", "--json"],
        b"body { color: #eee; }",
    );
    assert_eq!(css_set.status.code(), Some(0));
    let css_raw = env.run(&["prefs", "theme-css", "get", "--raw"]);
    assert_eq!(css_raw.stdout, b"body { color: #eee; }");

    // 10. File Recovery inspection
    let _rec_files = env.run_ok_json(&["recovery", "files"]);

    // 11. Non-existent note -> exit 5 (NOT_FOUND)
    env.run_expect_code(&["note", "read", "DoesNotExist/Missing.md"], 5);
}

#[test]
fn target_a_local_embedded_conformance_and_capability_gates() {
    let tmp = tempdir().unwrap();
    let vault_dir = tmp.path().join("demo-local");
    copy_dir_recursive(&demo_vault_source_dir(), &vault_dir).unwrap();

    let env = CliEnv::new(vec![
        "--local".into(),
        vault_dir.to_string_lossy().into_owned(),
    ]);

    run_shared_core_matrix(&env);

    // Mode 1 capability gates: account, admin, collab, lock, and note edit --merge crdt MUST exit 7!
    env.run_expect_code(&["account", "me"], 7);
    env.run_expect_code(&["admin", "users", "list"], 7);
    env.run_expect_code(&["collab", "sessions"], 7);
    env.run_expect_code(&["lock", "list"], 7);
    env.run_expect_code(&["note", "edit", "Home.md", "--merge", "crdt"], 7);

    // Local Embedded MCP stdio handshake & tools/list
    verify_mcp_stdio_roundtrip(&env, None, false);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn target_b_local_daemon_loopback_http_and_uds_conformance() {
    // --- B1: Loopback HTTP (auth_mode = none) ---
    let tmp = tempdir().unwrap();
    let vault_http = tmp.path().join("demo-http");
    copy_dir_recursive(&demo_vault_source_dir(), &vault_http).unwrap();

    let mut cfg = ServerConfig::loopback(tmp.path().join("state-http"));
    cfg.listen_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg.initial_vaults.push(("demo".into(), vault_http));

    let handle = spawn_test_server(cfg).await.expect("spawn loopback daemon");
    let env_http = CliEnv::new(vec![
        "--server".into(),
        handle.base_url.clone(),
        "--vault".into(),
        "demo".into(),
    ]);

    run_shared_core_matrix(&env_http);

    // Auth-disabled gates on Mode 2 (`auth_mode = none`) -> exit 7
    env_http.run_expect_code(&["account", "me"], 7);
    env_http.run_expect_code(&["admin", "users", "list"], 7);

    // Collab & Advisory Locks on Mode 2
    let sessions = env_http.run_ok_json(&["collab", "sessions"]);
    assert_eq!(sessions["vault_id"], "demo");

    let cstatus = env_http.run_ok_json(&["collab", "status", "Home.md"]);
    assert_eq!(cstatus["path"], "Home.md");

    let flushed = env_http.run_ok_json(&["collab", "flush", "Home.md", "--capture-recovery"]);
    assert_eq!(flushed["path"], "Home.md");

    let _pset = env_http.run_ok_json(&[
        "collab", "presence", "set", "--path", "Home.md", "--mode", "editing", "--ttl", "30",
    ]);
    let pget = env_http.run_ok_json(&["collab", "presence", "get", "--path", "Home.md"]);
    assert!(!pget["entries"].as_array().unwrap().is_empty());

    // Lock acquire -> list -> write without lock_id fails with 423 (exit 6) -> write with --lock-id succeeds -> release
    let lock = env_http.run_ok_json(&[
        "lock",
        "acquire",
        "Home.md",
        "--ttl",
        "120",
        "--reason",
        "cli test lock",
    ]);
    let lock_id = lock["lock_id"].as_str().unwrap().to_owned();
    let llist = env_http.run_ok_json(&["lock", "list"]);
    assert!(
        llist["locks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l["lock_id"] == lock_id)
    );

    let locked_fail = env_http.run_with_stdin(
        &["note", "write", "Home.md", "-", "--json"],
        b"blocked write\n",
    );
    assert_eq!(locked_fail.status.code(), Some(6));
    let locked_err: Value = serde_json::from_slice(&locked_fail.stderr).unwrap();
    assert_eq!(locked_err["code"], "locked");

    let cur_home = env_http.run(&["note", "read", "Home.md", "--raw"]);
    let locked_ok = env_http.run_with_stdin(
        &[
            "note",
            "write",
            "Home.md",
            "-",
            "--lock-id",
            &lock_id,
            "--json",
        ],
        &cur_home.stdout,
    );
    assert_eq!(locked_ok.status.code(), Some(0));

    let _rel = env_http.run_ok_json(&["lock", "release", "Home.md", "--lock-id", &lock_id]);

    // Vault collab settings
    let vs = env_http.run_ok_json(&[
        "vault-settings",
        "set",
        "--collab-max-editors",
        "16",
        "--collab-flush-ms",
        "1000",
    ]);
    assert_eq!(vs["collab"]["max_editors_per_note"], 16);
    assert_eq!(vs["collab"]["flush_debounce_ms"], 1000);

    handle.shutdown().await;

    // --- B2: Unix Domain Socket (0600, auth_mode = none) ---
    #[cfg(unix)]
    {
        let vault_uds = tmp.path().join("demo-uds");
        copy_dir_recursive(&demo_vault_source_dir(), &vault_uds).unwrap();
        let sock_path = tmp.path().join("rustidian-cli.sock");

        let mut ucfg = ServerConfig::loopback(tmp.path().join("state-uds"));
        ucfg.unix_socket = Some(sock_path.clone());
        ucfg.initial_vaults.push(("demo".into(), vault_uds));

        let uhandle = spawn_test_server(ucfg).await.expect("spawn UDS daemon");
        let env_uds = CliEnv::new(vec![
            "--server".into(),
            format!("unix://{}", sock_path.display()),
            "--vault".into(),
            "demo".into(),
        ]);
        run_shared_core_matrix(&env_uds);
        uhandle.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn target_c_authenticated_oauth2_embedded_rbac_scopes_and_mcp_stdio() {
    let tmp = tempdir().unwrap();
    let vault_a = tmp.path().join("vault-a");
    let state_dir = tmp.path().join("state-auth");
    let pat_file = tmp.path().join("owner.pat");
    copy_dir_recursive(&demo_vault_source_dir(), &vault_a).unwrap();

    let mut cfg = ServerConfig::loopback(state_dir);
    cfg.listen_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg.auth_mode = AuthMode::OAuth2Embedded;
    cfg.initial_vaults.push(("alpha".into(), vault_a));
    cfg.bootstrap_owner = Some(("owner".into(), "OwnerPass123!".into()));
    cfg.bootstrap_owner_pat_file = Some(pat_file.clone());

    let handle = spawn_test_server(cfg).await.expect("spawn oauth2 server");
    let owner_pat = fs::read_to_string(&pat_file).unwrap().trim().to_owned();

    // 1. Unauthenticated access -> 401 -> exit 3
    let unauth_env = CliEnv::new(vec!["--server".into(), handle.base_url.clone()]);
    unauth_env.run_expect_code(&["vault", "list"], 3);

    // 2. Owner authenticated via RUSTIDIAN_TOKEN
    let owner_env = CliEnv::new(vec![
        "--server".into(),
        handle.base_url.clone(),
        "--vault".into(),
        "alpha".into(),
    ])
    .with_env("RUSTIDIAN_TOKEN", &owner_pat);

    let whoami = owner_env.run_ok_json(&["server", "whoami"]);
    assert_eq!(whoami["username"], "owner");
    assert_eq!(whoami["role"], "owner");

    // 3. Self-service account commands
    let me = owner_env.run_ok_json(&["account", "me"]);
    assert_eq!(me["username"], "owner");

    let updated_me = owner_env.run_ok_json(&["account", "update", "--display-name", "CLI Owner"]);
    assert_eq!(updated_me["display_name"], "CLI Owner");

    // Mint a read-only PAT (vaults:read,notes:read)
    let ro_pat_resp = owner_env.run_ok_json(&[
        "account",
        "tokens",
        "create",
        "ci-ro",
        "--scopes",
        "vaults:read,notes:read",
        "--vaults",
        "alpha",
    ]);
    let ro_pat = ro_pat_resp["token"].as_str().unwrap().to_owned();
    let ro_pat_id = ro_pat_resp["id"].as_str().unwrap().to_owned();

    let tokens = owner_env.run_ok_json(&["account", "tokens", "list"]);
    assert!(
        tokens["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["id"] == ro_pat_id)
    );

    // Read-only PAT can read notes, but is denied writes (exit 4 + required_scopes) and admin (exit 4)!
    let ro_env = CliEnv::new(vec![
        "--server".into(),
        handle.base_url.clone(),
        "--vault".into(),
        "alpha".into(),
    ])
    .with_env("RUSTIDIAN_TOKEN", &ro_pat);

    let _ro_read = ro_env.run_ok_json(&["note", "read", "Home.md", "--metadata-only"]);
    let write_denied =
        ro_env.run_expect_code(&["note", "create", "Denied.md", "--content", "nope"], 4);
    let denied_stderr = String::from_utf8_lossy(&write_denied.stderr);
    assert!(
        denied_stderr.contains("required_scopes") || denied_stderr.contains("notes:write"),
        "expected scope hint on stderr, got: {denied_stderr}"
    );
    ro_env.run_expect_code(&["admin", "users", "list"], 4);

    // Revoke read-only PAT -> now returns 401 (exit 3)
    let _revoked = owner_env.run_ok_json(&["account", "tokens", "revoke", &ro_pat_id, "--yes"]);
    ro_env.run_expect_code(&["vault", "list"], 3);

    // 4. Admin commands: users, grants, invites, collab, audit
    let created_user = owner_env.run_with_stdin(
        &[
            "admin",
            "users",
            "create",
            "alice",
            "--role",
            "member",
            "--display-name",
            "Alice",
            "--password-stdin",
            "--json",
        ],
        b"AliceSecret123!\n",
    );
    assert_eq!(created_user.status.code(), Some(0));
    let alice: Value = serde_json::from_slice(&created_user.stdout).unwrap();
    let alice_id = alice["id"].as_str().unwrap().to_owned();

    let ulist = owner_env.run_ok_json(&["admin", "users", "list"]);
    assert!(
        ulist["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|u| u["username"] == "alice")
    );

    let grant = owner_env.run_ok_json(&["admin", "grants", "set", &alice_id, "alpha", "write"]);
    assert_eq!(grant["permission"], "write");
    let grants = owner_env.run_ok_json(&["admin", "grants", "list", &alice_id]);
    assert_eq!(grants["items"].as_array().unwrap().len(), 1);
    let _grm = owner_env.run_ok_json(&["admin", "grants", "rm", &alice_id, "alpha"]);

    let invite = owner_env.run_ok_json(&[
        "admin",
        "invites",
        "create",
        "--role",
        "viewer",
        "--grant",
        "alpha=read",
    ]);
    let invite_id = invite["id"].as_str().unwrap().to_owned();
    let _inv_list = owner_env.run_ok_json(&["admin", "invites", "list"]);
    let _inv_rev = owner_env.run_ok_json(&["admin", "invites", "revoke", &invite_id, "--yes"]);

    let _acollab = owner_env.run_ok_json(&["admin", "collab", "list"]);
    let audit = owner_env.run_ok_json(&["admin", "audit", "list", "--limit", "20"]);
    assert!(!audit["items"].as_array().unwrap().is_empty());

    let _susp = owner_env.run_ok_json(&["admin", "users", "suspend", &alice_id, "--yes"]);
    let _react = owner_env.run_ok_json(&["admin", "users", "reactivate", &alice_id]);
    let _udel = owner_env.run_ok_json(&["admin", "users", "delete", &alice_id, "--yes"]);

    // 5. MCP inspection (`mcp tools`, `mcp resources`) and `mcp serve --stdio` remote bridge!
    let mcp_tools = owner_env.run_ok_json(&["mcp", "tools"]);
    assert_eq!(
        mcp_tools["tools"].as_array().unwrap().len(),
        120,
        "authenticated owner must see all 120 canonical MCP tools"
    );

    let mcp_resources = owner_env.run_ok_json(&["mcp", "resources", "--templates"]);
    assert!(!mcp_resources["resources"].as_array().unwrap().is_empty());
    assert!(
        !mcp_resources["resource_templates"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    verify_mcp_stdio_roundtrip(&owner_env, Some("alpha"), true);

    handle.shutdown().await;
}

/// Spawns `rustidian-cli mcp serve --stdio`, exchanges newline-delimited JSON-RPC 2.0 frames
/// (`initialize` -> `notifications/initialized` -> `tools/list` -> `tools/call`), and verifies
/// strict stdout JSON-RPC framing and clean exit 0 on stdin EOF.
fn verify_mcp_stdio_roundtrip(env: &CliEnv, vault_id: Option<&str>, expect_120_tools: bool) {
    let mut child = env
        .cmd(&["mcp", "serve", "--stdio"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn rustidian-cli mcp serve --stdio");

    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);

    // 1. initialize
    let init_req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": { "name": "cli-conformance", "version": "0.1.0" }
        }
    });
    writeln!(stdin, "{init_req}").unwrap();
    stdin.flush().unwrap();

    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let init_resp: Value = serde_json::from_str(&line)
        .unwrap_or_else(|e| panic!("non-JSON stdout from mcp serve ({e}): {line:?}"));
    assert_eq!(init_resp["id"], 1);
    assert_eq!(init_resp["result"]["protocolVersion"], "2025-11-25");

    // 2. notifications/initialized
    writeln!(
        stdin,
        "{}",
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })
    )
    .unwrap();
    stdin.flush().unwrap();

    // 3. tools/list
    writeln!(
        stdin,
        "{}",
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} })
    )
    .unwrap();
    stdin.flush().unwrap();

    line.clear();
    reader.read_line(&mut line).unwrap();
    let tools_resp: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(tools_resp["id"], 2);
    let tools = tools_resp["result"]["tools"].as_array().unwrap();
    if expect_120_tools {
        assert_eq!(tools.len(), 120);
    } else {
        assert!(!tools.is_empty());
    }

    // 4. tools/call (`note_list`)
    let call_args = match vault_id {
        Some(v) => json!({ "vault_id": v }),
        None => json!({}),
    };
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "note_list",
                "arguments": call_args
            }
        })
    )
    .unwrap();
    stdin.flush().unwrap();

    line.clear();
    reader.read_line(&mut line).unwrap();
    let call_resp: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(call_resp["id"], 3);
    assert_ne!(call_resp["result"]["isError"], true);

    // 5. Close stdin -> clean exit 0
    drop(stdin);
    let status = child.wait().expect("wait mcp stdio child");
    assert_eq!(status.code(), Some(0));
}

#[test]
fn dot_rustidian_hint_ignores_token_with_warning_profiles_and_completions() {
    let tmp = tempdir().unwrap();
    let vault_dir = tmp.path().join("hint-vault");
    copy_dir_recursive(&demo_vault_source_dir(), &vault_dir).unwrap();

    let project_dir = tmp.path().join("project");
    let nested_dir = project_dir.join("a/b/c");
    fs::create_dir_all(&nested_dir).unwrap();

    // Write `.rustidian` with a forbidden `token` key + valid `server` key.
    let dot_file = project_dir.join(".rustidian");
    fs::write(
        &dot_file,
        format!(
            "server = \"local://{}\"\ntoken = \"rstd_pat_should_be_ignored\"\n",
            vault_dir.display()
        ),
    )
    .unwrap();

    let env = CliEnv::new(vec![]).with_cwd(nested_dir);
    let out = env.run(&["vault", "info", "--json"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("ignoring 'token'"),
        "expected stderr warning about ignored token in .rustidian, got: {stderr}"
    );
    let info: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(info["note_count"].as_u64().unwrap() > 0);

    // Profile CRUD (`cli.toml` mode 0600, zero secrets)
    let prof_env = CliEnv::new(vec![]);
    let _added = prof_env.run_ok_json(&[
        "server",
        "add",
        "demo",
        &format!("local://{}", vault_dir.display()),
        "--use",
    ]);
    let listed = prof_env.run_ok_json(&["server", "list"]);
    assert_eq!(listed["active_profile"], "demo");
    let _shown = prof_env.run_ok_json(&["server", "show"]);

    let cli_toml = prof_env.xdg_config.join("rustidian/cli.toml");
    assert!(cli_toml.is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&cli_toml).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "cli.toml must have 0600 permissions");
    }

    let _removed = prof_env.run_ok_json(&["server", "remove", "demo", "--yes"]);

    // Shell completions
    let comp = prof_env.run(&["completions", "bash"]);
    assert_eq!(comp.status.code(), Some(0));
    let script = String::from_utf8_lossy(&comp.stdout);
    assert!(script.contains("rustidian-cli"));

    // Unreachable transport -> exit 9
    let bad_net = CliEnv::new(vec![
        "--server".into(),
        "unix:///tmp/rustidian-definitely-nonexistent-socket.sock".into(),
    ]);
    bad_net.run_expect_code(&["server", "health"], 9);

    // Bad flags -> exit 2
    let bad_flag = prof_env.run(&["--not-a-real-flag"]);
    assert_eq!(bad_flag.status.code(), Some(2));
}

#[allow(dead_code)]
fn _keep_path_import(_: &Path) {}
