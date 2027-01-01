//! Complete `clap` CLI definition matching `docs/specs/CLI_SURFACE.md` §2 & §4.

use crate::output::OutputFormat;
use clap::{ArgAction, Args, Parser, Subcommand, ValueEnum};
use clap_complete::Shell;
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(
    name = "rustidian-cli",
    version,
    about = "Backend-blind CLI and MCP stdio bridge for Rustidian vaults, daemons, and remote servers",
    propagate_version = true
)]
pub struct Cli {
    #[command(flatten)]
    pub global: GlobalArgs,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Args, Debug, Clone)]
pub struct GlobalArgs {
    /// Target backend: https://..., http://127.0.0.1:<port>, unix:///path/to/server.sock, or local://<dir>
    #[arg(short = 's', long = "server", global = true, conflicts_with_all = ["local", "profile"])]
    pub server: Option<String>,

    /// Convenience alias for --server local://<DIR>
    #[arg(short = 'L', long = "local", global = true, conflicts_with_all = ["server", "profile"])]
    pub local: Option<PathBuf>,

    /// Named connection profile from $XDG_CONFIG_HOME/rustidian/cli.toml
    #[arg(short = 'p', long = "profile", global = true, conflicts_with_all = ["server", "local"])]
    pub profile: Option<String>,

    /// Active vault selector (exact vault_id or unique case-insensitive vault name)
    #[arg(long = "vault", global = true)]
    pub vault: Option<String>,

    /// Bearer token or PAT (rstd_pat_...) override (prefer --token-env or RUSTIDIAN_TOKEN)
    #[arg(long = "token", global = true, conflicts_with = "token_env")]
    pub token: Option<String>,

    /// Environment variable name containing the Bearer token or PAT
    #[arg(long = "token-env", global = true, conflicts_with = "token")]
    pub token_env: Option<String>,

    /// Output format on stdout (text, json, ndjson, raw)
    #[arg(
        short = 'f',
        long = "format",
        global = true,
        value_enum,
        conflicts_with = "json"
    )]
    pub format: Option<OutputFormat>,

    /// Shorthand alias for --format json
    #[arg(long = "json", global = true, conflicts_with = "format")]
    pub json: bool,

    /// Suppress non-essential stderr notices and hints
    #[arg(short = 'q', long = "quiet", global = true)]
    pub quiet: bool,

    /// Increase diagnostic logging on stderr (-v, -vv)
    #[arg(short = 'v', long = "verbose", global = true, action = ArgAction::Count)]
    pub verbose: u8,

    /// Disable ANSI color/styling
    #[arg(long = "no-color", global = true)]
    pub no_color: bool,

    /// Automatically confirm destructive prompts without reading from TTY
    #[arg(short = 'y', long = "yes", global = true)]
    pub yes: bool,

    /// Per-request timeout duration (e.g. 500ms, 15s, 2m)
    #[arg(long = "timeout", global = true)]
    pub timeout: Option<String>,

    /// Explicitly allow non-loopback plain HTTP (fail-closed by default)
    #[arg(long = "allow-insecure-http", global = true)]
    pub allow_insecure_http: bool,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Manage connection profiles, server discovery, and authentication
    #[command(alias = "profile")]
    Server {
        #[command(subcommand)]
        command: ServerCommand,
    },
    /// Manage vaults, status, reindexing, tree, and real-time event streams
    Vault {
        #[command(subcommand)]
        command: VaultCommand,
    },
    /// Byte-exact note CRUD, patching, inspection, and surgical frontmatter properties
    Note {
        #[command(subcommand)]
        command: NoteCommand,
    },
    /// Create and recursively copy folders
    Folder {
        #[command(subcommand)]
        command: FolderCommand,
    },
    /// Link-aware rename, move, and reversible trash
    Entry {
        #[command(subcommand)]
        command: EntryCommand,
    },
    /// List and restore trashed entries
    Trash {
        #[command(subcommand)]
        command: TrashCommand,
    },
    /// Binary attachment upload, download, and import
    Attachment {
        #[command(subcommand)]
        command: AttachmentCommand,
    },
    /// Excalidraw (.excalidraw.md) drawing operations
    Drawing {
        #[command(subcommand)]
        command: DrawingCommand,
    },
    /// Fuzzy file search, full-text query, Dataview tables, and link resolution
    Search {
        #[command(subcommand)]
        command: SearchCommand,
    },
    /// Global/local knowledge graph and focus facets
    Graph {
        #[command(subcommand)]
        command: GraphCommand,
    },
    /// Daily note aid
    Daily {
        #[command(subcommand)]
        command: DailyCommand,
    },
    /// Periodic note aid (weekly, monthly, quarterly, yearly)
    Periodic(PeriodicArgs),
    /// Unique (Zettelkasten) note aid
    Unique {
        #[command(subcommand)]
        command: UniqueCommand,
    },
    /// Pick a random note from the vault
    Random(RandomArgs),
    /// List and render note templates
    Template {
        #[command(subcommand)]
        command: TemplateCommand,
    },
    /// Get or set synced home note
    Home {
        #[command(subcommand)]
        command: HomeCommand,
    },
    /// File Recovery history, diffs, and non-destructive restore
    Recovery {
        #[command(subcommand)]
        command: RecoveryCommand,
    },
    /// Manage vault bookmarks
    Bookmark {
        #[command(subcommand)]
        command: BookmarkCommand,
    },
    /// Manage custom file explorer ordering
    ExplorerOrder {
        #[command(subcommand)]
        command: ExplorerOrderCommand,
    },
    /// Manage saved named workspace layouts
    Workspace {
        #[command(subcommand)]
        command: WorkspaceCommand,
    },
    /// Manage saved Markdown table column layouts
    TableLayouts {
        #[command(subcommand)]
        command: TableLayoutsCommand,
    },
    /// Read or patch mutable per-vault settings (including collab controls)
    VaultSettings {
        #[command(subcommand)]
        command: VaultSettingsCommand,
    },
    /// Synced user profile preferences, theme CSS, hotkeys, frecency, and drawing library
    Prefs {
        #[command(subcommand)]
        command: PrefsCommand,
    },
    /// Resolve obsidian:// or rustidian:// deep links
    Uri {
        #[command(subcommand)]
        command: UriCommand,
    },
    /// Real-time collaborative editing rooms, sync, flush, watch, and presence
    Collab {
        #[command(subcommand)]
        command: CollabCommand,
    },
    /// Renewable advisory lease locks
    Lock {
        #[command(subcommand)]
        command: LockCommand,
    },
    /// Self-service user account, password, sessions, PATs, and OAuth consents
    Account {
        #[command(subcommand)]
        command: AccountCommand,
    },
    /// Server administration (users, vault grants, invites, OAuth clients, collab, audit)
    Admin {
        #[command(subcommand)]
        command: AdminCommand,
    },
    /// MCP stdio bridge and live tool/resource inspection
    Mcp {
        #[command(subcommand)]
        command: McpCommand,
    },
    /// Generate shell completion scripts
    Completions {
        #[arg(value_enum)]
        shell: Shell,
    },
}

// ============================================================================
// Common ValueEnums
// ============================================================================

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum ConflictPolicyArg {
    Fail,
    Copy,
    Overwrite,
}

impl From<ConflictPolicyArg> for rustidian_protocol::ConflictResolution {
    fn from(value: ConflictPolicyArg) -> Self {
        match value {
            ConflictPolicyArg::Fail => Self::Fail,
            ConflictPolicyArg::Copy => Self::Copy,
            ConflictPolicyArg::Overwrite => Self::Overwrite,
        }
    }
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum VaultPermissionArg {
    None,
    Read,
    Write,
    Admin,
}

impl From<VaultPermissionArg> for rustidian_protocol::VaultPermission {
    fn from(value: VaultPermissionArg) -> Self {
        match value {
            VaultPermissionArg::None => Self::None,
            VaultPermissionArg::Read => Self::Read,
            VaultPermissionArg::Write => Self::Write,
            VaultPermissionArg::Admin => Self::Admin,
        }
    }
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum ServerRoleArg {
    Viewer,
    Member,
    Admin,
    Owner,
}

impl From<ServerRoleArg> for rustidian_protocol::ServerRole {
    fn from(value: ServerRoleArg) -> Self {
        match value {
            ServerRoleArg::Viewer => Self::Viewer,
            ServerRoleArg::Member => Self::Member,
            ServerRoleArg::Admin => Self::Admin,
            ServerRoleArg::Owner => Self::Owner,
        }
    }
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum UpdateLinksArg {
    Auto,
    Yes,
    No,
    Plan,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum MergeModeArg {
    Cas,
    Crdt,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum PropTypeArg {
    Auto,
    String,
    Number,
    Bool,
    List,
    Json,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum NoteSortArg {
    Path,
    Modified,
    Created,
    Size,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum SearchKindArg {
    All,
    Notes,
    Folders,
    Links,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum PeriodicArg {
    Weekly,
    Monthly,
    Quarterly,
    Yearly,
}

impl From<PeriodicArg> for rustidian_protocol::PeriodicGranularity {
    fn from(value: PeriodicArg) -> Self {
        match value {
            PeriodicArg::Weekly => Self::Weekly,
            PeriodicArg::Monthly => Self::Monthly,
            PeriodicArg::Quarterly => Self::Quarterly,
            PeriodicArg::Yearly => Self::Yearly,
        }
    }
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum AppearanceArg {
    System,
    Light,
    Dark,
}

impl From<AppearanceArg> for rustidian_protocol::AppearanceMode {
    fn from(value: AppearanceArg) -> Self {
        match value {
            AppearanceArg::System => Self::System,
            AppearanceArg::Light => Self::Light,
            AppearanceArg::Dark => Self::Dark,
        }
    }
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum InviteStatusArg {
    Pending,
    Accepted,
    Redeemed,
    Expired,
    Revoked,
}

impl From<InviteStatusArg> for rustidian_protocol::InviteStatus {
    fn from(value: InviteStatusArg) -> Self {
        match value {
            InviteStatusArg::Pending => Self::Pending,
            InviteStatusArg::Accepted | InviteStatusArg::Redeemed => Self::Redeemed,
            InviteStatusArg::Expired => Self::Expired,
            InviteStatusArg::Revoked => Self::Revoked,
        }
    }
}

// ============================================================================
// 4.1 server (profile)
// ============================================================================

#[derive(Subcommand, Debug)]
pub enum ServerCommand {
    /// Add or update a named connection profile in cli.toml
    Add {
        name: String,
        url_or_path: String,
        #[arg(long = "use")]
        make_active: bool,
    },
    /// List configured profiles
    List,
    /// Set active_profile in cli.toml
    Use { name: String },
    /// Show resolved configuration for a profile
    Show { name: Option<String> },
    /// Remove a profile and its stored credentials
    Remove { name: String },
    /// Check server health (/v1/health)
    Health,
    /// Inspect server version, auth_mode, features, and limits (/v1/capabilities)
    Capabilities,
    /// Authenticate the active/selected profile via OAuth 2.1 PKCE or PAT
    Login {
        #[arg(long = "scopes")]
        scopes: Option<String>,
        #[arg(long = "no-browser")]
        no_browser: bool,
        #[arg(long = "manual")]
        manual: bool,
        #[arg(long = "token-stdin")]
        token_stdin: bool,
        #[arg(long = "resource")]
        resource: Option<String>,
    },
    /// Revoke and clear stored credentials
    Logout {
        #[arg(long = "all")]
        all: bool,
    },
    /// Show current authenticated principal (/v1/me)
    Whoami,
}

// ============================================================================
// 4.2 vault
// ============================================================================

#[derive(Subcommand, Debug)]
pub enum VaultCommand {
    /// List accessible vaults
    List,
    /// Create or register a vault
    Create {
        name: String,
        #[arg(long = "id")]
        id: Option<String>,
        #[arg(long = "subdir")]
        subdir: Option<String>,
        #[arg(long = "no-create-if-missing")]
        no_create_if_missing: bool,
        #[arg(long = "default-permission", value_enum)]
        default_permission: Option<VaultPermissionArg>,
    },
    /// Show vault metadata and permissions
    #[command(alias = "get")]
    Info { vault: Option<String> },
    /// Update vault metadata and default permission
    Update {
        vault: Option<String>,
        #[arg(long = "name")]
        name: Option<String>,
        #[arg(long = "pinned")]
        pinned: Option<bool>,
        #[arg(long = "default-permission", value_enum)]
        default_permission: Option<VaultPermissionArg>,
        #[arg(long = "if-match")]
        if_match: Option<String>,
    },
    /// Unregister a vault (and delete files only with --delete-files)
    Delete {
        vault: String,
        #[arg(long = "delete-files")]
        delete_files: bool,
    },
    /// Show vault index status
    Status,
    /// Trigger vault re-scan/re-index
    Reindex {
        #[arg(long = "wait")]
        wait: bool,
    },
    /// Print effective merged vault configuration
    Config,
    /// Display vault hierarchy tree
    Tree {
        #[arg(long = "prefix")]
        prefix: Option<String>,
        #[arg(long = "include-timestamps")]
        include_timestamps: bool,
    },
    /// Stream real-time vault events (SSE / local watcher)
    Watch {
        #[arg(long = "since")]
        since: Option<String>,
        #[arg(long = "event")]
        events: Vec<String>,
        #[arg(long = "no-heartbeat")]
        no_heartbeat: bool,
    },
}

// ============================================================================
// 4.3 note
// ============================================================================

#[derive(Subcommand, Debug)]
pub enum NoteCommand {
    /// List notes in the active vault
    List {
        #[arg(long = "prefix")]
        prefix: Option<String>,
        #[arg(long = "tag")]
        tag: Option<String>,
        #[arg(long = "sort", value_enum)]
        sort: Option<NoteSortArg>,
        #[arg(long = "limit")]
        limit: Option<u32>,
        #[arg(long = "cursor")]
        cursor: Option<String>,
    },
    /// Create a new note atomically
    Create {
        path: Option<String>,
        #[arg(long = "folder")]
        folder: Option<String>,
        #[arg(long = "content")]
        content: Option<String>,
        #[arg(long = "file")]
        file: Option<PathBuf>,
        #[arg(long = "stdin")]
        stdin: bool,
        #[arg(long = "on-conflict", value_enum)]
        on_conflict: Option<ConflictPolicyArg>,
        #[arg(long = "auto-suffix")]
        auto_suffix: bool,
        #[arg(long = "print-revision")]
        print_revision: bool,
    },
    /// Read note bytes or JSON metadata
    Read {
        path: String,
        #[arg(long = "offset")]
        offset: Option<u64>,
        #[arg(long = "limit")]
        limit: Option<u64>,
        #[arg(long = "raw")]
        raw: bool,
        #[arg(long = "metadata-only")]
        metadata_only: bool,
    },
    /// Write exact UTF-8 note bytes atomically
    Write {
        path: String,
        /// '-' to read exact UTF-8 bytes from stdin
        source: Option<String>,
        #[arg(long = "file")]
        file: Option<PathBuf>,
        #[arg(long = "content")]
        content: Option<String>,
        #[arg(long = "create-parents")]
        create_parents: bool,
        #[arg(long = "no-recovery")]
        no_recovery: bool,
        #[arg(long = "if-match")]
        if_match: Option<String>,
        #[arg(long = "if-not-exists")]
        if_not_exists: bool,
        #[arg(long = "on-conflict", value_enum)]
        on_conflict: Option<ConflictPolicyArg>,
        #[arg(long = "lock-id")]
        lock_id: Option<String>,
        #[arg(long = "print-revision")]
        print_revision: bool,
    },
    /// Apply concurrent surgical byte-range edits or CRDT three-way text merge
    Patch {
        path: String,
        /// Surgical byte-range edit formatted as <start>:<end>:<replacement>
        #[arg(long = "edit")]
        edits: Vec<String>,
        /// JSON file or '-' containing array of {start_byte, end_byte, replacement}
        #[arg(long = "edits-json")]
        edits_json: Option<String>,
        /// File or '-' containing target text for three-way CRDT merge
        #[arg(long = "three-way")]
        three_way: Option<String>,
        #[arg(long = "base-revision")]
        base_revision: Option<String>,
        #[arg(long = "if-match")]
        if_match: Option<String>,
        #[arg(long = "lock-id")]
        lock_id: Option<String>,
        #[arg(long = "origin-hint")]
        origin_hint: Option<String>,
        #[arg(long = "strict")]
        strict: bool,
        #[arg(long = "print-revision")]
        print_revision: bool,
    },
    /// Safe CAS read-modify-write append
    Append {
        path: String,
        /// '-' to read exact UTF-8 bytes from stdin
        source: Option<String>,
        #[arg(long = "content")]
        content: Option<String>,
        #[arg(long = "file")]
        file: Option<PathBuf>,
        #[arg(long = "separator", default_value = "\n")]
        separator: String,
        #[arg(long = "no-separator")]
        no_separator: bool,
        #[arg(long = "create")]
        create: bool,
        #[arg(long = "max-retries", default_value_t = 3)]
        max_retries: u32,
        #[arg(long = "lock-id")]
        lock_id: Option<String>,
        #[arg(long = "print-revision")]
        print_revision: bool,
    },
    /// Open note in $VISUAL/$EDITOR with CAS or CRDT merge protection
    Edit {
        path: String,
        #[arg(long = "editor")]
        editor: Option<String>,
        #[arg(long = "create")]
        create: bool,
        #[arg(long = "merge", value_enum)]
        merge: Option<MergeModeArg>,
        #[arg(long = "on-conflict", value_enum)]
        on_conflict: Option<ConflictPolicyArg>,
        #[arg(long = "lock-id")]
        lock_id: Option<String>,
        #[arg(long = "origin-hint")]
        origin_hint: Option<String>,
    },
    /// Atomically duplicate a note
    Duplicate {
        path: String,
        #[arg(long = "to")]
        to: Option<String>,
    },
    /// Convert HTML to Markdown and write atomically
    ImportHtml {
        path: String,
        /// Local .html file path or '-' for stdin
        html_source: String,
        #[arg(long = "source-url")]
        source_url: Option<String>,
        #[arg(long = "include-source-frontmatter")]
        include_source_frontmatter: bool,
        #[arg(long = "if-match")]
        if_match: Option<String>,
        #[arg(long = "on-conflict", value_enum)]
        on_conflict: Option<ConflictPolicyArg>,
    },
    /// List document headings
    Outline { path: String },
    /// List addressable heading/block anchors or resolve a fragment
    Blocks {
        path: String,
        #[arg(long = "fragment")]
        fragment: Option<String>,
    },
    /// List outgoing wikilinks and Markdown links
    Links { path: String },
    /// List incoming backlinks
    Backlinks { path: String },
    /// Inspect and surgically edit YAML frontmatter properties
    Prop {
        #[command(subcommand)]
        command: PropCommand,
    },
}

#[derive(Subcommand, Debug)]
pub enum PropCommand {
    /// Get all frontmatter properties or a single key
    Get { path: String, key: Option<String> },
    /// Surgically set a frontmatter property
    Set {
        path: String,
        key: String,
        value: String,
        #[arg(long = "type", value_enum, default_value = "auto")]
        value_type: PropTypeArg,
        #[arg(long = "if-match")]
        if_match: Option<String>,
        #[arg(long = "lock-id")]
        lock_id: Option<String>,
    },
    /// Surgically remove a frontmatter property
    Rm {
        path: String,
        key: String,
        #[arg(long = "if-match")]
        if_match: Option<String>,
        #[arg(long = "lock-id")]
        lock_id: Option<String>,
    },
}

// ============================================================================
// 4.4 folder, entry, trash
// ============================================================================

#[derive(Subcommand, Debug)]
pub enum FolderCommand {
    /// Create a folder
    Create {
        path: String,
        #[arg(long = "no-parents")]
        no_parents: bool,
    },
    /// Recursively copy a folder
    Copy {
        from: String,
        target_parent: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
pub enum EntryCommand {
    /// Rename a note, attachment, or folder with optional link updates
    Rename {
        from: String,
        to: String,
        #[arg(long = "update-links", value_enum, default_value = "auto")]
        update_links: UpdateLinksArg,
        #[arg(long = "if-match")]
        if_match: Option<String>,
        #[arg(long = "lock-id")]
        lock_id: Option<String>,
    },
    /// Move one or more entries into a target folder
    Move {
        #[arg(required = true)]
        sources: Vec<String>,
        #[arg(long = "to", required = true)]
        to: String,
        #[arg(long = "create-folder")]
        create_folder: bool,
        #[arg(long = "update-links", value_enum, default_value = "auto")]
        update_links: UpdateLinksArg,
    },
    /// Move entries to reversible trash
    Trash {
        #[arg(required = true)]
        paths: Vec<String>,
        #[arg(long = "if-match")]
        if_match: Vec<String>,
    },
}

#[derive(Subcommand, Debug)]
pub enum TrashCommand {
    /// List trashed entries
    List {
        #[arg(long = "limit")]
        limit: Option<u32>,
        #[arg(long = "cursor")]
        cursor: Option<String>,
    },
    /// Restore trashed entries by trash_id
    Restore {
        trash_id: String,
        #[arg(long = "target-path")]
        target_path: Option<String>,
        #[arg(long = "on-conflict", value_enum)]
        on_conflict: Option<ConflictPolicyArg>,
    },
}

// ============================================================================
// 4.5 attachment, drawing
// ============================================================================

#[derive(Subcommand, Debug)]
pub enum AttachmentCommand {
    /// List binary attachments
    List {
        #[arg(long = "prefix")]
        prefix: Option<String>,
        #[arg(long = "cursor")]
        cursor: Option<String>,
        #[arg(long = "limit")]
        limit: Option<u32>,
    },
    /// Download attachment bytes
    Get {
        path: String,
        #[arg(short = 'o', long = "output")]
        output: Option<PathBuf>,
        #[arg(long = "force")]
        force: bool,
        #[arg(long = "range")]
        range: Option<String>,
    },
    /// Upload exact binary bytes at <path>
    Put {
        path: String,
        /// Local file path or '-' for stdin
        source: String,
        #[arg(long = "mime")]
        mime: Option<String>,
        #[arg(long = "create-parents")]
        create_parents: bool,
        #[arg(long = "if-match")]
        if_match: Option<String>,
        #[arg(long = "lock-id")]
        lock_id: Option<String>,
    },
    /// Import attachment using vault attachment folder rules
    Import {
        /// Local file path or '-' for stdin
        source: String,
        #[arg(long = "filename")]
        filename: Option<String>,
        #[arg(long = "for-note")]
        for_note: Option<String>,
        #[arg(long = "folder")]
        folder: Option<String>,
        #[arg(long = "mime")]
        mime: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
pub enum DrawingCommand {
    /// Create a new .excalidraw.md drawing note
    Create {
        #[arg(long = "folder")]
        folder: Option<String>,
        #[arg(long = "title")]
        title: Option<String>,
        #[arg(long = "now")]
        now: Option<String>,
    },
    /// Read a .excalidraw.md drawing (or extract decoded scene JSON)
    Read {
        path: String,
        #[arg(long = "scene-json")]
        scene_json: bool,
        #[arg(long = "raw")]
        raw: bool,
    },
    /// Write a .excalidraw.md drawing atomically
    Write {
        path: String,
        /// '-' to read from stdin
        source: Option<String>,
        #[arg(long = "file")]
        file: Option<PathBuf>,
        #[arg(long = "scene-json")]
        scene_json: bool,
        #[arg(long = "if-match")]
        if_match: Option<String>,
        #[arg(long = "if-not-exists")]
        if_not_exists: bool,
        #[arg(long = "on-conflict", value_enum)]
        on_conflict: Option<ConflictPolicyArg>,
        #[arg(long = "lock-id")]
        lock_id: Option<String>,
    },
}

// ============================================================================
// 4.6 search, graph
// ============================================================================

#[derive(Subcommand, Debug)]
pub enum SearchCommand {
    /// Fuzzy file/folder/link search
    Files {
        query: String,
        #[arg(long = "kind", value_enum, default_value = "all")]
        kind: SearchKindArg,
        #[arg(long = "limit", default_value_t = 50)]
        limit: usize,
    },
    /// Full-text search grammar query
    Query {
        expr: String,
        #[arg(long = "limit")]
        limit: Option<u32>,
        #[arg(long = "cursor")]
        cursor: Option<String>,
        #[arg(long = "no-previews")]
        no_previews: bool,
    },
    /// Evaluate a Dataview TABLE query
    Dataview {
        expr: Option<String>,
        #[arg(long = "file")]
        file: Option<String>,
        #[arg(long = "source-path")]
        source_path: Option<String>,
        #[arg(long = "today")]
        today: Option<String>,
    },
    /// Resolve a wikilink or Markdown link target
    ResolveLink {
        /// Source note path (or target if --from is used)
        first: String,
        /// Target link string when positional <from> is provided
        second: Option<String>,
        #[arg(long = "from")]
        from: Option<String>,
    },
}

#[derive(Args, Debug, Clone)]
pub struct GraphFilterArgs {
    #[arg(long = "filter", default_value = "")]
    pub filter: String,
    #[arg(long = "author")]
    pub authors: Vec<String>,
    #[arg(long = "type")]
    pub note_types: Vec<String>,
    #[arg(long = "folder")]
    pub folders: Vec<String>,
    #[arg(long = "show-authors")]
    pub show_authors: bool,
    #[arg(long = "tags")]
    pub tags: bool,
    #[arg(long = "attachments")]
    pub attachments: bool,
    #[arg(long = "existing-only")]
    pub existing_only: bool,
    #[arg(long = "orphans", conflicts_with = "no_orphans")]
    pub orphans: bool,
    #[arg(long = "no-orphans", conflicts_with = "orphans")]
    pub no_orphans: bool,
    /// Color group query formatted as QUERY=RRGGBBAA
    #[arg(long = "group")]
    pub groups: Vec<String>,
}

#[derive(Subcommand, Debug)]
pub enum GraphCommand {
    /// Compute the global knowledge graph
    Global(GraphFilterArgs),
    /// Compute the N-hop local neighborhood graph centered on <path>
    Local {
        path: String,
        #[arg(long = "depth", default_value_t = 1)]
        depth: u8,
        #[arg(long = "incoming", conflicts_with = "no_incoming")]
        incoming: bool,
        #[arg(long = "no-incoming", conflicts_with = "incoming")]
        no_incoming: bool,
        #[arg(long = "outgoing", conflicts_with = "no_outgoing")]
        outgoing: bool,
        #[arg(long = "no-outgoing", conflicts_with = "outgoing")]
        no_outgoing: bool,
        #[arg(long = "neighbor-links")]
        neighbor_links: bool,
        #[command(flatten)]
        filters: GraphFilterArgs,
    },
    /// List available graph focus facets
    Facets,
}

// ============================================================================
// 4.7 daily, periodic, unique, random, template, home
// ============================================================================

#[derive(Subcommand, Debug)]
pub enum DailyCommand {
    /// Open or create the daily note
    Open {
        #[arg(long = "date")]
        date: Option<String>,
        #[arg(long = "now")]
        now: Option<String>,
        #[arg(long = "read")]
        read: bool,
        #[arg(long = "path-only")]
        path_only: bool,
        #[arg(long = "no-create")]
        no_create: bool,
    },
}

#[derive(Args, Debug)]
pub struct PeriodicArgs {
    #[arg(value_enum)]
    pub periodicity: PeriodicArg,
    #[arg(long = "date")]
    pub date: Option<String>,
    #[arg(long = "now")]
    pub now: Option<String>,
    #[arg(long = "read")]
    pub read: bool,
    #[arg(long = "path-only")]
    pub path_only: bool,
    #[arg(long = "no-create")]
    pub no_create: bool,
}

#[derive(Subcommand, Debug)]
pub enum UniqueCommand {
    /// Create a timestamped unique (Zettelkasten) note
    Create {
        #[arg(long = "title")]
        title: Option<String>,
        #[arg(long = "link-only")]
        link_only: bool,
        #[arg(long = "now")]
        now: Option<String>,
        #[arg(long = "read")]
        read: bool,
    },
}

#[derive(Args, Debug)]
pub struct RandomArgs {
    #[arg(long = "exclude")]
    pub exclude: Option<String>,
    #[arg(long = "read")]
    pub read: bool,
}

#[derive(Subcommand, Debug)]
pub enum TemplateCommand {
    /// List discovered template notes
    List,
    /// Expand template tokens
    Render {
        template_path: Option<String>,
        #[arg(long = "title", default_value = "")]
        title: String,
        #[arg(long = "date")]
        date: Option<String>,
        #[arg(long = "now")]
        now: Option<String>,
        #[arg(long = "raw-template")]
        raw_template: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
pub enum HomeCommand {
    /// Get the synced home note target
    Get,
    /// Set or clear the synced home note target
    Set {
        path: Option<String>,
        #[arg(long = "vault-id")]
        vault_id: Option<String>,
        #[arg(long = "clear")]
        clear: bool,
    },
}

// ============================================================================
// 4.8 recovery
// ============================================================================

#[derive(Subcommand, Debug)]
pub enum RecoveryCommand {
    /// List vault paths with stored File Recovery snapshots
    Files {
        #[arg(long = "prefix")]
        prefix: Option<String>,
        #[arg(long = "limit")]
        limit: Option<usize>,
        #[arg(long = "cursor")]
        cursor: Option<String>,
    },
    /// List snapshots for a note path
    Versions {
        path: String,
        #[arg(long = "limit")]
        limit: Option<usize>,
        #[arg(long = "cursor")]
        cursor: Option<String>,
    },
    /// Output saved snapshot content
    Show {
        path: String,
        version_id: u64,
        #[arg(long = "raw")]
        raw: bool,
    },
    /// Diff a snapshot against current or another version_id
    Diff {
        path: String,
        version_id: u64,
        #[arg(long = "against")]
        against: Option<String>,
    },
    /// Restore a snapshot atomically
    Restore {
        path: String,
        version_id: u64,
        #[arg(long = "target-path")]
        target_path: Option<String>,
        #[arg(long = "on-conflict", value_enum)]
        on_conflict: Option<ConflictPolicyArg>,
    },
    /// Clear File Recovery history
    Clear,
}

// ============================================================================
// 4.9 bookmark, explorer-order, workspace, table-layouts, vault-settings
// ============================================================================

#[derive(Subcommand, Debug)]
pub enum BookmarkCommand {
    List,
    Add {
        path: String,
        #[arg(long = "title")]
        title: Option<String>,
        #[arg(long = "index")]
        index: Option<usize>,
        #[arg(long = "if-match")]
        if_match: Option<String>,
    },
    Update {
        index: usize,
        #[arg(long = "path")]
        path: Option<String>,
        #[arg(long = "title")]
        title: Option<String>,
        #[arg(long = "move-to")]
        move_to: Option<usize>,
        #[arg(long = "if-match")]
        if_match: Option<String>,
    },
    Rm {
        index: usize,
        #[arg(long = "if-match")]
        if_match: Option<String>,
    },
    Reorder {
        #[arg(long = "file")]
        file: Option<String>,
        #[arg(long = "indices")]
        indices: Option<String>,
        #[arg(long = "if-match")]
        if_match: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
pub enum ExplorerOrderCommand {
    Get,
    Set {
        source: String,
        #[arg(long = "merge")]
        merge: bool,
        #[arg(long = "if-match")]
        if_match: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
pub enum WorkspaceCommand {
    List,
    Show {
        name: String,
    },
    Save {
        name: String,
        source: String,
        #[arg(long = "activate")]
        activate: bool,
        #[arg(long = "if-not-exists")]
        if_not_exists: bool,
    },
    Rm {
        name: String,
    },
    Activate {
        name: String,
    },
}

#[derive(Subcommand, Debug)]
pub enum TableLayoutsCommand {
    Get,
    Set {
        source: String,
        #[arg(long = "merge")]
        merge: bool,
        #[arg(long = "if-match")]
        if_match: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
pub enum VaultSettingsCommand {
    Get,
    Set {
        #[arg(long = "always-update-links")]
        always_update_links: Option<bool>,
        #[arg(long = "attachment-folder")]
        attachment_folder: Option<String>,
        #[arg(long = "collab-enabled")]
        collab_enabled: Option<bool>,
        #[arg(long = "collab-max-editors")]
        collab_max_editors: Option<u32>,
        #[arg(long = "collab-flush-ms")]
        collab_flush_ms: Option<u32>,
        #[arg(long = "collab-agent-presence")]
        collab_agent_presence: Option<bool>,
        #[arg(long = "collab-excalidraw-crdt")]
        collab_excalidraw_crdt: Option<bool>,
        #[arg(long = "patch-json")]
        patch_json: Option<String>,
        #[arg(long = "if-match")]
        if_match: Option<String>,
    },
}

// ============================================================================
// 4.10 prefs, uri
// ============================================================================

#[derive(Subcommand, Debug)]
pub enum PrefsCommand {
    Get,
    Set {
        #[arg(long = "palette")]
        palette: Option<String>,
        #[arg(long = "appearance", value_enum)]
        appearance: Option<AppearanceArg>,
        #[arg(long = "font-size")]
        font_size: Option<f32>,
        #[arg(long = "math-percent")]
        math_percent: Option<f32>,
        #[arg(long = "autosave")]
        autosave: Option<bool>,
        #[arg(long = "patch-json")]
        patch_json: Option<String>,
    },
    ThemeCss {
        #[command(subcommand)]
        command: ThemeCssCommand,
    },
    Hotkeys {
        #[command(subcommand)]
        command: HotkeysCommand,
    },
    Frecency {
        #[command(subcommand)]
        command: FrecencyCommand,
    },
    DrawingLibrary {
        #[command(subcommand)]
        command: DrawingLibraryCommand,
    },
}

#[derive(Subcommand, Debug)]
pub enum ThemeCssCommand {
    Get {
        #[arg(long = "raw")]
        raw: bool,
    },
    Set {
        source: Option<String>,
        #[arg(long = "clear")]
        clear: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum HotkeysCommand {
    Get,
    Set {
        source: String,
        #[arg(long = "merge")]
        merge: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum FrecencyCommand {
    List {
        #[arg(long = "limit")]
        limit: Option<usize>,
    },
    Record {
        path: String,
        #[arg(long = "opened-at")]
        opened_at: Option<i64>,
    },
}

#[derive(Subcommand, Debug)]
pub enum DrawingLibraryCommand {
    Get {
        #[arg(long = "raw")]
        raw: bool,
    },
    Set {
        source: String,
        #[arg(long = "merge")]
        merge: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum UriCommand {
    Resolve {
        uri: String,
        #[arg(long = "current-vault")]
        current_vault: Option<String>,
    },
}

// ============================================================================
// 4.11 collab, lock
// ============================================================================

#[derive(Subcommand, Debug)]
pub enum CollabCommand {
    /// List active collaborative CRDT rooms in the vault
    Sessions,
    /// Show collaborative room status for a note
    Status { path: String },
    /// Exchange CRDT state vectors and delta frames over HTTP
    Sync {
        path: String,
        #[arg(long = "state-vector", default_value = "")]
        state_vector: String,
        #[arg(long = "compaction-epoch")]
        compaction_epoch: Option<u64>,
        #[arg(long = "updates")]
        updates: Vec<String>,
        #[arg(long = "client-seq")]
        client_seq: Option<u64>,
        #[arg(long = "flush")]
        flush: bool,
        #[arg(long = "lock-id")]
        lock_id: Option<String>,
    },
    /// Materialize active CRDT room bytes atomically to disk
    Flush {
        path: String,
        #[arg(long = "capture-recovery")]
        capture_recovery: bool,
    },
    /// Stream live rustidian.collab.v1 observer frames
    Watch {
        path: Option<String>,
        #[arg(long = "event")]
        events: Vec<String>,
    },
    /// Manage ephemeral vault presence
    Presence {
        #[command(subcommand)]
        command: PresenceCommand,
    },
}

#[derive(Subcommand, Debug)]
pub enum PresenceCommand {
    Get {
        #[arg(long = "path")]
        path: Option<String>,
    },
    Set {
        #[arg(long = "path")]
        path: Option<String>,
        #[arg(long = "clear")]
        clear: bool,
        #[arg(long = "mode")]
        mode: Option<String>,
        #[arg(long = "cursor")]
        cursor: Option<usize>,
        #[arg(long = "section")]
        section: Option<String>,
        #[arg(long = "activity")]
        activity: Option<String>,
        #[arg(long = "ttl")]
        ttl: Option<u32>,
    },
}

#[derive(Subcommand, Debug)]
pub enum LockCommand {
    /// List active advisory lease locks
    List {
        #[arg(long = "prefix")]
        prefix: Option<String>,
    },
    /// Acquire or renew an advisory lease lock
    Acquire {
        path: String,
        #[arg(long = "ttl")]
        ttl: Option<u32>,
        #[arg(long = "reason")]
        reason: Option<String>,
        #[arg(long = "lock-id")]
        lock_id: Option<String>,
        #[arg(long = "force")]
        force: bool,
    },
    /// Release an advisory lease lock
    Release {
        path: String,
        #[arg(long = "lock-id")]
        lock_id: Option<String>,
        #[arg(long = "force")]
        force: bool,
    },
}

// ============================================================================
// 4.12 account
// ============================================================================

#[derive(Subcommand, Debug)]
pub enum AccountCommand {
    Me,
    Update {
        #[arg(long = "display-name")]
        display_name: Option<String>,
        #[arg(long = "email")]
        email: Option<String>,
    },
    Password {
        #[arg(long = "keep-sessions")]
        keep_sessions: bool,
        #[arg(long = "password-fd")]
        password_fd: Option<i32>,
    },
    Sessions {
        #[command(subcommand)]
        command: AccountSessionsCommand,
    },
    Tokens {
        #[command(subcommand)]
        command: AccountTokensCommand,
    },
    Consents {
        #[command(subcommand)]
        command: AccountConsentsCommand,
    },
}

#[derive(Subcommand, Debug)]
pub enum AccountSessionsCommand {
    List,
    Revoke { session_id: String },
}

#[derive(Subcommand, Debug)]
pub enum AccountTokensCommand {
    List,
    Create {
        name: String,
        #[arg(long = "scopes", required = true)]
        scopes: String,
        #[arg(long = "vaults")]
        vaults: Option<String>,
        #[arg(long = "expires-in-days")]
        expires_in_days: Option<u32>,
    },
    Revoke {
        token_id: String,
    },
}

#[derive(Subcommand, Debug)]
pub enum AccountConsentsCommand {
    List,
    Revoke { client_id: String },
}

// ============================================================================
// 4.13 admin
// ============================================================================

#[derive(Subcommand, Debug)]
pub enum AdminCommand {
    Users {
        #[command(subcommand)]
        command: AdminUsersCommand,
    },
    Grants {
        #[command(subcommand)]
        command: AdminGrantsCommand,
    },
    Invites {
        #[command(subcommand)]
        command: AdminInvitesCommand,
    },
    Clients {
        #[command(subcommand)]
        command: AdminClientsCommand,
    },
    Collab {
        #[command(subcommand)]
        command: AdminCollabCommand,
    },
    Audit {
        #[command(subcommand)]
        command: AdminAuditCommand,
    },
}

#[derive(Subcommand, Debug)]
pub enum AdminUsersCommand {
    List {
        #[arg(long = "role", value_enum)]
        role: Option<ServerRoleArg>,
        #[arg(long = "disabled")]
        disabled: Option<bool>,
        #[arg(long = "query")]
        query: Option<String>,
        #[arg(long = "limit")]
        limit: Option<u32>,
        #[arg(long = "cursor")]
        cursor: Option<String>,
    },
    Create {
        username: String,
        #[arg(long = "role", value_enum)]
        role: ServerRoleArg,
        #[arg(long = "display-name")]
        display_name: Option<String>,
        #[arg(long = "email")]
        email: Option<String>,
        #[arg(long = "password-stdin")]
        password_stdin: bool,
        #[arg(long = "external-subject")]
        external_subject: Option<String>,
    },
    Get {
        user_id: String,
    },
    Update {
        user_id: String,
        #[arg(long = "display-name")]
        display_name: Option<String>,
        #[arg(long = "email")]
        email: Option<String>,
        #[arg(long = "role", value_enum)]
        role: Option<ServerRoleArg>,
        #[arg(long = "disabled")]
        disabled: Option<bool>,
    },
    Suspend {
        user_id: String,
    },
    Reactivate {
        user_id: String,
    },
    Delete {
        user_id: String,
    },
    ResetPassword {
        user_id: String,
        #[arg(long = "password-stdin")]
        password_stdin: bool,
        #[arg(long = "keep-sessions")]
        keep_sessions: bool,
    },
    RevokeSessions {
        user_id: String,
        #[arg(long = "include-oauth-tokens")]
        include_oauth_tokens: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum AdminGrantsCommand {
    List {
        user_id: String,
    },
    Set {
        user_id: String,
        vault_id: String,
        #[arg(value_enum)]
        permission: VaultPermissionArg,
    },
    Rm {
        user_id: String,
        vault_id: String,
    },
}

#[derive(Subcommand, Debug)]
pub enum AdminInvitesCommand {
    List {
        #[arg(long = "status", value_enum)]
        status: Option<InviteStatusArg>,
        #[arg(long = "cursor")]
        cursor: Option<String>,
        #[arg(long = "limit")]
        limit: Option<u32>,
    },
    Create {
        #[arg(long = "role", value_enum)]
        role: ServerRoleArg,
        #[arg(long = "email")]
        email: Option<String>,
        /// Repeatable vault grant formatted as <vault_id>=<none|read|write|admin>
        #[arg(long = "grant")]
        grants: Vec<String>,
        #[arg(long = "expires-in-hours", default_value_t = 72)]
        expires_in_hours: u32,
    },
    Revoke {
        invite_id: String,
    },
}

#[derive(Subcommand, Debug)]
pub enum AdminClientsCommand {
    List {
        #[arg(long = "limit")]
        limit: Option<u32>,
        #[arg(long = "cursor")]
        cursor: Option<String>,
    },
    Revoke {
        client_id: String,
    },
}

#[derive(Subcommand, Debug)]
pub enum AdminCollabCommand {
    #[command(alias = "sessions")]
    List {
        #[arg(long = "user")]
        user_filter: Option<String>,
        #[arg(long = "cursor")]
        cursor: Option<String>,
        #[arg(long = "limit")]
        limit: Option<u32>,
    },
    Disconnect {
        session_id: String,
    },
}

#[derive(Subcommand, Debug)]
pub enum AdminAuditCommand {
    List {
        #[arg(long = "actor-id")]
        actor_id: Option<String>,
        #[arg(long = "action")]
        action: Option<String>,
        #[arg(long = "since")]
        since: Option<String>,
        #[arg(long = "until")]
        until: Option<String>,
        #[arg(long = "cursor")]
        cursor: Option<String>,
        #[arg(long = "limit")]
        limit: Option<u32>,
    },
}

// ============================================================================
// 4.14 mcp
// ============================================================================

#[derive(Subcommand, Debug)]
pub enum McpCommand {
    /// Serve newline-delimited JSON-RPC 2.0 MCP over stdio
    Serve {
        #[arg(long = "stdio", default_value_t = true)]
        stdio: bool,
        #[arg(long = "read-only")]
        read_only: bool,
        #[arg(long = "protocol-version")]
        protocol_version: Option<String>,
    },
    /// List live MCP tools visible to the current principal
    Tools {
        #[arg(long = "domain")]
        domain: Option<String>,
        #[arg(long = "schemas")]
        schemas: bool,
    },
    /// List static resources and URI templates
    Resources {
        #[arg(long = "templates")]
        templates: bool,
    },
}
