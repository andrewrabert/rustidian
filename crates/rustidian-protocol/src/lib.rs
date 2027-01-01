//! Pure wire protocol crate for Rustidian client–server, collaborative editing,
//! OAuth 2.1, and native plugin v4 contracts.
//!
//! This crate intentionally carries zero UI, async runtime, database, or filesystem
//! dependencies so it can be shared identically across `rustidian-core`,
//! `rustidian-client`, `rustidian-server`, `rustidian-cli`, desktop/Android GUIs,
//! and native plugins.

pub mod auth_dto;
pub mod capabilities;
pub mod collab;
pub mod events;
pub mod ids;
pub mod plugin;
pub mod problem;
pub mod vault_dto;

pub use auth_dto::*;
pub use capabilities::*;
pub use collab::*;
pub use events::*;
pub use ids::*;
pub use plugin::*;
pub use problem::*;
pub use vault_dto::*;

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use std::collections::BTreeMap;
    use std::str::FromStr;

    fn sample_time() -> chrono::DateTime<chrono::Utc> {
        chrono::Utc
            .with_ymd_and_hms(2026, 4, 15, 14, 30, 0)
            .single()
            .expect("valid timestamp")
    }

    #[test]
    fn vault_path_accepts_valid_paths_and_root() {
        let p = VaultPath::new("Projects/2026/Roadmap.md").expect("valid path");
        assert_eq!(p.as_str(), "Projects/2026/Roadmap.md");
        assert!(!p.is_root());
        assert_eq!(p.file_name(), Some("Roadmap.md"));
        assert_eq!(p.extension(), Some("md"));
        assert_eq!(
            p.parent().as_ref().map(VaultPath::as_str),
            Some("Projects/2026")
        );

        let top = VaultPath::new("README.md").expect("top-level file");
        assert_eq!(top.parent(), Some(VaultPath::root()));
        assert_eq!(VaultPath::root().parent(), None);
        assert!(VaultPath::root().is_root());

        let folder = VaultPath::new_folder("").expect("root folder allowed");
        assert_eq!(folder, VaultPath::root());
        let joined = folder.join("Notes/Hello.md").expect("join from root");
        assert_eq!(joined.as_str(), "Notes/Hello.md");

        let sub = VaultPath::new("Notes")
            .unwrap()
            .join("Sub/Page.md")
            .unwrap();
        assert_eq!(sub.as_str(), "Notes/Sub/Page.md");

        // Unicode, spaces, and dotfiles (not `.` or `..`) are valid vault paths.
        assert!(VaultPath::new("日本語/ノート 1.md").is_ok());
        assert!(VaultPath::new(".hidden/file.md").is_ok());
        assert!(VaultPath::new("folder/..double-dot-prefix.md").is_ok());
    }

    #[test]
    fn vault_path_rejects_traversal_and_unsafe_characters() {
        assert_eq!(VaultPath::new(""), Err(VaultPathError::Empty));

        let invalid_cases = [
            ("/", VaultPathError::LeadingSlash),
            ("/etc/passwd", VaultPathError::LeadingSlash),
            ("Notes/", VaultPathError::TrailingSlash),
            ("Notes/Sub/", VaultPathError::TrailingSlash),
            ("Notes//Sub.md", VaultPathError::EmptySegment),
            (".", VaultPathError::DotSegment),
            ("./Notes.md", VaultPathError::DotSegment),
            ("Notes/./Sub.md", VaultPathError::DotSegment),
            ("..", VaultPathError::ParentTraversal),
            ("../secret.md", VaultPathError::ParentTraversal),
            ("Notes/../secret.md", VaultPathError::ParentTraversal),
            ("Notes/Sub/..", VaultPathError::ParentTraversal),
            ("Notes\\Sub.md", VaultPathError::Backslash),
            ("Notes\0.md", VaultPathError::ControlChar),
            ("Notes\nSub.md", VaultPathError::ControlChar),
            ("Notes\rSub.md", VaultPathError::ControlChar),
            ("Notes\x1f.md", VaultPathError::ControlChar),
            ("Notes\x7f.md", VaultPathError::ControlChar),
        ];

        for (raw, expected) in invalid_cases {
            assert_eq!(
                VaultPath::new(raw),
                Err(expected.clone()),
                "VaultPath::new should reject {raw:?}"
            );
            assert_eq!(
                VaultPath::new_folder(raw),
                Err(expected),
                "VaultPath::new_folder should reject {raw:?}"
            );
            let json = serde_json::to_string(raw).unwrap();
            assert!(
                serde_json::from_str::<VaultPath>(&json).is_err(),
                "VaultPath deserialization should reject {raw:?}"
            );
        }

        // Root round-trips cleanly through JSON.
        let root_json = serde_json::to_string(&VaultPath::root()).unwrap();
        assert_eq!(root_json, "\"\"");
        let parsed_root: VaultPath = serde_json::from_str(&root_json).unwrap();
        assert_eq!(parsed_root, VaultPath::root());
    }

    #[test]
    fn ids_auth_mode_roles_permissions_and_scopes() {
        assert!(ServerId::local().is_local());
        assert_eq!(ServerId::local().as_str(), "local");
        assert!(!ServerId::new("srv_prod").is_local());

        let rev = Revision::new("rev_42_abc");
        assert_eq!(rev.to_etag(), "\"rev_42_abc\"");
        assert_eq!(Revision::from_etag("\"rev_42_abc\""), rev);
        assert_eq!(Revision::from_etag("W/\"rev_42_abc\""), rev);

        // AuthMode serde
        for (mode, wire) in [
            (AuthMode::None, "\"none\""),
            (AuthMode::OAuth2Embedded, "\"oauth2-embedded\""),
            (AuthMode::OAuth2External, "\"oauth2-external\""),
        ] {
            assert_eq!(serde_json::to_string(&mode).unwrap(), wire);
            assert_eq!(serde_json::from_str::<AuthMode>(wire).unwrap(), mode);
        }

        // ServerRole ordering & serde
        assert!(ServerRole::Viewer < ServerRole::Member);
        assert!(ServerRole::Member < ServerRole::Admin);
        assert!(ServerRole::Admin < ServerRole::Owner);
        for (role, wire) in [
            (ServerRole::Viewer, "\"viewer\""),
            (ServerRole::Member, "\"member\""),
            (ServerRole::Admin, "\"admin\""),
            (ServerRole::Owner, "\"owner\""),
        ] {
            assert_eq!(serde_json::to_string(&role).unwrap(), wire);
            assert_eq!(serde_json::from_str::<ServerRole>(wire).unwrap(), role);
        }

        // VaultPermission ordering & serde
        assert!(VaultPermission::None < VaultPermission::Read);
        assert!(VaultPermission::Read < VaultPermission::Write);
        assert!(VaultPermission::Write < VaultPermission::Admin);
        assert!(!VaultPermission::None.can_read());
        assert!(VaultPermission::Read.can_read() && !VaultPermission::Read.can_write());
        assert!(VaultPermission::Write.can_write() && !VaultPermission::Write.can_admin());
        assert!(VaultPermission::Admin.can_admin());

        // All 12 canonical OAuth scopes
        assert_eq!(OAuthScope::ALL.len(), 12);
        for &scope in OAuthScope::ALL {
            let s = scope.as_str();
            assert_eq!(OAuthScope::from_str(s).unwrap(), scope);
            let json = serde_json::to_string(&scope).unwrap();
            assert_eq!(json, format!("\"{s}\""));
            assert_eq!(serde_json::from_str::<OAuthScope>(&json).unwrap(), scope);
        }
        assert!(OAuthScope::from_str("invalid:scope").is_err());
    }

    #[test]
    fn problem_details_all_17_codes_and_extensions() {
        assert_eq!(ProblemCode::ALL.len(), 17);
        for &code in ProblemCode::ALL {
            let problem = ProblemDetails::new(code, "example detail")
                .with_instance("/v1/vaults/demo/notes/Test.md")
                .with_request_id("req_01");
            let json = serde_json::to_string(&problem).unwrap();
            let value: serde_json::Value = serde_json::from_str(&json).unwrap();
            assert_eq!(value["code"], code.as_str());
            assert_eq!(value["status"], code.default_status());
            assert_eq!(value["type"], code.problem_type_uri());
            let decoded: ProblemDetails = serde_json::from_str(&json).unwrap();
            assert_eq!(decoded, problem);
        }

        // RevisionMismatch with active collab metadata
        let rev_problem = ProblemDetails::revision_mismatch(
            "Note changed externally",
            Revision::new("rev_44_abc"),
            "a".repeat(64),
            sample_time(),
        )
        .with_collab_session(true, 3);
        assert_eq!(rev_problem.status, 412);
        let rev_json = serde_json::to_value(&rev_problem).unwrap();
        assert_eq!(rev_json["code"], "revision_mismatch");
        assert_eq!(rev_json["current_revision"], "rev_44_abc");
        assert_eq!(rev_json["active_collab_session"], true);
        assert_eq!(rev_json["active_editors_count"], 3);
        let roundtrip: ProblemDetails = serde_json::from_value(rev_json).unwrap();
        assert_eq!(roundtrip, rev_problem);

        // Locked (423) with both top-level fields and nested `lock` summary
        let lock_info = LockedResourceInfo {
            lock_id: "lck_01".into(),
            path: Some(VaultPath::new("Assets/Diagram.pdf").unwrap()),
            owner_user_id: UserId::new("usr_alice"),
            owner_display_name: "Alice Rivera".into(),
            expires_at: sample_time(),
            reason: Some("Annotating diagram".into()),
        };
        let locked_problem = ProblemDetails::locked("Locked by Alice", lock_info);
        assert_eq!(locked_problem.status, 423);
        let locked_json = serde_json::to_value(&locked_problem).unwrap();
        assert_eq!(locked_json["code"], "locked");
        assert_eq!(locked_json["lock_id"], "lck_01");
        assert_eq!(locked_json["owner_user_id"], "usr_alice");
        assert_eq!(locked_json["lock"]["lock_id"], "lck_01");
        let roundtrip: ProblemDetails = serde_json::from_value(locked_json).unwrap();
        assert_eq!(roundtrip, locked_problem);
    }

    #[test]
    fn server_events_all_24_variants_round_trip() {
        let path = VaultPath::new("Projects/Roadmap.md").unwrap();
        let path2 = VaultPath::new("Projects/Roadmap-v2.md").unwrap();
        let ts = NodeTimestamps {
            created_ms: Some(1_700_000_000_000),
            modified_ms: Some(1_700_000_100_000),
            size_bytes: 512,
        };
        let lock = AdvisoryLock {
            lock_id: "lck_01".into(),
            vault_id: VaultId::new("demo"),
            path: VaultPath::new("Assets/Arch.pdf").unwrap(),
            owner_user_id: UserId::new("usr_alice"),
            owner_display_name: "Alice".into(),
            client_kind: CollabClientKind::Desktop,
            reason: Some("Review".into()),
            acquired_at: sample_time(),
            expires_at: sample_time(),
        };
        let presence = PresenceEntry {
            session_id: "cs_01".into(),
            user_id: UserId::new("usr_bob"),
            display_name: "Bob".into(),
            client_kind: CollabClientKind::Mcp,
            color_slot: 2,
            path: Some(path.clone()),
            mode: Some("live".into()),
            activity_label: Some("Claude editing §2".into()),
            section: Some("§2".into()),
            updated_at: sample_time(),
            expires_at: sample_time(),
        };

        let all_events = vec![
            ServerEvent::NoteUpserted {
                path: path.clone(),
                revision: Revision::new("rev_1"),
                timestamps: ts,
                aliases: vec!["Roadmap".into()],
                tags: vec!["planning".into()],
            },
            ServerEvent::NoteDeleted { path: path.clone() },
            ServerEvent::NoteRenamed {
                from: path.clone(),
                to: path2.clone(),
                is_folder: false,
            },
            ServerEvent::FolderCreated {
                path: VaultPath::new("Projects").unwrap(),
            },
            ServerEvent::FolderDeleted {
                path: VaultPath::new("Archive").unwrap(),
            },
            ServerEvent::AttachmentUpserted {
                path: VaultPath::new("Assets/logo.png").unwrap(),
                revision: Revision::new("rev_2"),
                timestamps: ts,
            },
            ServerEvent::AttachmentDeleted {
                path: VaultPath::new("Assets/logo.png").unwrap(),
            },
            ServerEvent::ConfigChanged,
            ServerEvent::TrashChanged,
            ServerEvent::RecoverySnapshotRecorded {
                path: path.clone(),
                version_id: 7,
            },
            ServerEvent::RecoveryCleared,
            ServerEvent::BookmarksUpdated,
            ServerEvent::ExplorerOrderUpdated,
            ServerEvent::WorkspacesUpdated,
            ServerEvent::TableLayoutsUpdated,
            ServerEvent::ProfileUpdated,
            ServerEvent::AuthPermissionsChanged,
            ServerEvent::VaultReindexed,
            ServerEvent::VaultResyncRequired {
                reason: "replay buffer overflow".into(),
            },
            ServerEvent::CollabSessionStarted {
                doc_id: "doc_1".into(),
                path: path.clone(),
                doc_kind: CollabDocKind::Markdown,
                session_id: "cs_1".into(),
                user_id: UserId::new("usr_alice"),
                display_name: "Alice".into(),
                client_kind: CollabClientKind::Desktop,
                mode: CollabMode::Write,
                active_editors_count: 1,
            },
            ServerEvent::CollabSessionEnded {
                doc_id: "doc_1".into(),
                path: path.clone(),
                session_id: "cs_1".into(),
                user_id: UserId::new("usr_alice"),
                active_editors_count: 0,
                room_closed: true,
            },
            ServerEvent::CollabPresenceChanged {
                path: path.clone(),
                participants: vec![presence],
            },
            ServerEvent::LockChanged {
                path: VaultPath::new("Assets/Arch.pdf").unwrap(),
                action: LockChangeAction::Acquired,
                lock: Some(lock),
            },
            ServerEvent::Heartbeat,
        ];

        assert_eq!(all_events.len(), 24);
        assert_eq!(ServerEvent::ALL_EVENT_NAMES.len(), 24);

        for (idx, event) in all_events.into_iter().enumerate() {
            assert_eq!(event.event_name(), ServerEvent::ALL_EVENT_NAMES[idx]);

            let envelope = EventEnvelope {
                id: format!("evt_{idx}"),
                event: event.clone(),
                vault_id: VaultId::new("demo"),
                vault_revision: idx as u64 + 1,
                timestamp: sample_time(),
                mutation_id: (idx == 0).then(|| MutationId::new("mut_1")),
            };

            let val = serde_json::to_value(&envelope).unwrap();
            assert_eq!(val["event"], ServerEvent::ALL_EVENT_NAMES[idx]);
            assert!(
                val["payload"].is_object(),
                "event {} must serialize an object payload",
                ServerEvent::ALL_EVENT_NAMES[idx]
            );
            let decoded: EventEnvelope = serde_json::from_value(val).unwrap();
            assert_eq!(decoded, envelope);

            // Standalone ServerEvent also round-trips cleanly.
            let standalone = serde_json::to_string(&event).unwrap();
            let decoded_event: ServerEvent = serde_json::from_str(&standalone).unwrap();
            assert_eq!(decoded_event, event);
        }
    }

    #[test]
    fn collab_wire_frames_round_trip() {
        assert_eq!(COLLAB_SUBPROTOCOL, "rustidian.collab.v1");
        let path = VaultPath::new("Projects/Spec.md").unwrap();
        let selection = RelativeSelection {
            anchor: RelativeAnchor {
                item_id: Some((42, 10)),
                assoc: AnchorAssoc::After,
            },
            head: RelativeAnchor {
                item_id: Some((42, 24)),
                assoc: AnchorAssoc::Before,
            },
        };
        let participant = ParticipantSummary {
            session_id: "cs_1".into(),
            user_id: UserId::new("usr_alice"),
            display_name: "Alice".into(),
            client_kind: CollabClientKind::Desktop,
            mode: CollabMode::Write,
            color_slot: 0,
            activity_label: None,
            joined_at: sample_time(),
        };

        let frames = vec![
            CollabWireFrame::Hello {
                protocol: COLLAB_SUBPROTOCOL.into(),
                client_kind: CollabClientKind::Desktop,
                client_version: "0.1.17".into(),
                device_id: "dev_1".into(),
                extensions: vec!["binary_updates".into()],
            },
            CollabWireFrame::SubscribeDoc {
                path: path.clone(),
                mode: CollabMode::Write,
                state_vector: Some("AAAA".into()),
                compaction_epoch: Some(1),
                base_sha256: None,
            },
            CollabWireFrame::UnsubscribeDoc {
                doc_id: "doc_1".into(),
            },
            CollabWireFrame::client_doc_update("doc_1", 7, MutationId::new("mut_7"), "AQID"),
            CollabWireFrame::server_doc_update(
                "doc_1",
                12,
                99,
                CollabEditOrigin::ExternalFs,
                None,
                None,
                "BAUG",
            ),
            CollabWireFrame::AwarenessUpdate {
                doc_id: "doc_1".into(),
                cursor: Some(selection.clone()),
                mode: Some("live".into()),
                active_table_cell: Some(ActiveTableCell {
                    table: 0,
                    row: 1,
                    col: 2,
                }),
                drawing_pointer: Some(DrawingPointer {
                    x: 120.5,
                    y: 45.25,
                    tool: "rectangle".into(),
                    selected_element_ids: vec!["el_1".into()],
                }),
                editing_section: Some("§2".into()),
            },
            CollabWireFrame::Ping { ts_ms: 12345 },
            CollabWireFrame::Welcome {
                session_id: "cs_1".into(),
                actor_id: 99,
                user_id: UserId::new("usr_alice"),
                display_name: "Alice".into(),
                effective_permission: VaultPermission::Write,
                granted_scopes: vec![OAuthScope::VaultsRead, OAuthScope::NotesWrite],
                limits: CollabSessionLimits {
                    max_collab_update_bytes: 1_048_576,
                    flush_debounce_ms: 1_500,
                    awareness_ttl_ms: 30_000,
                },
                extensions: vec![],
            },
            CollabWireFrame::DocSyncStep1 {
                doc_id: "doc_1".into(),
                path: path.clone(),
                doc_kind: CollabDocKind::Markdown,
                compaction_epoch: 1,
                state_vector: "AAAA".into(),
                revision: Revision::new("rev_10"),
                effective_mode: CollabMode::Write,
                participants: vec![participant],
            },
            CollabWireFrame::DocSyncStep2 {
                doc_id: "doc_1".into(),
                update: "AQID".into(),
                reset_required: false,
                revision: Revision::new("rev_10"),
            },
            CollabWireFrame::DocAck {
                doc_id: "doc_1".into(),
                client_seq: 7,
                server_seq: 12,
                materialized_revision: Some(Revision::new("rev_11")),
            },
            CollabWireFrame::AwarenessState {
                doc_id: "doc_1".into(),
                states: vec![AwarenessPeerState {
                    session_id: "cs_2".into(),
                    user_id: UserId::new("usr_bob"),
                    display_name: "Bob".into(),
                    client_kind: CollabClientKind::Android,
                    color_slot: 1,
                    path: Some(path.clone()),
                    mode: Some("live".into()),
                    selection: Some(selection),
                    active_table_cell: None,
                    drawing_pointer: None,
                    activity_label: None,
                    updated_at: sample_time(),
                    expires_at: sample_time(),
                }],
                removed_session_ids: vec!["cs_0".into()],
            },
            CollabWireFrame::DocRelocated {
                doc_id: "doc_1".into(),
                old_path: path.clone(),
                new_path: VaultPath::new("Projects/Spec-v2.md").unwrap(),
                revision: Revision::new("rev_12"),
            },
            CollabWireFrame::DocClosed {
                doc_id: "doc_1".into(),
                path,
                reason: CollabCloseReason::Trashed,
                final_revision: Some(Revision::new("rev_12")),
            },
            CollabWireFrame::PermissionChanged {
                vault_id: VaultId::new("demo"),
                effective_permission: VaultPermission::Read,
                doc_modes: vec![DocModeChange {
                    doc_id: "doc_1".into(),
                    mode: CollabMode::Read,
                }],
            },
            CollabWireFrame::PermissionRevoked {
                reason: PermissionRevokedReason::OAuthClientRevoked,
                detail: "OAuth consent revoked by user".into(),
            },
            CollabWireFrame::Error {
                doc_id: Some("doc_1".into()),
                client_seq: Some(8),
                problem: Box::new(ProblemDetails::collab_limit_reached("Max 32 editors")),
            },
            CollabWireFrame::Pong {
                ts_ms: 12345,
                server_ts_ms: 12349,
            },
        ];

        for frame in frames {
            let json = serde_json::to_string(&frame).unwrap();
            let decoded: CollabWireFrame = serde_json::from_str(&json).unwrap();
            assert_eq!(decoded, frame);
        }

        // Verify kebab-case origin wire format
        assert_eq!(
            serde_json::to_string(&CollabEditOrigin::ExternalFs).unwrap(),
            "\"external-fs\""
        );
        assert_eq!(
            serde_json::to_string(&CollabEditOrigin::HttpPatch).unwrap(),
            "\"http-patch\""
        );
        assert_eq!(
            serde_json::to_string(&CollabEditOrigin::HttpProperty).unwrap(),
            "\"http-property\""
        );
        assert_eq!(
            serde_json::to_string(&CollabEditOrigin::LinkRewrite).unwrap(),
            "\"link-rewrite\""
        );
    }

    #[test]
    fn plugin_v4_and_auth_dtos_round_trip() {
        assert_eq!(PLUGIN_PROTOCOL_VERSION, 4);
        let req = PluginHostRequest::ExportToVault {
            request_id: 1,
            suggested_folder: VaultPath::root(),
            stem: "Architecture".into(),
            extension: "png".into(),
            bytes: vec![137, 80, 78, 71],
        };
        let decoded: PluginHostRequest =
            serde_json::from_str(&serde_json::to_string(&req).unwrap()).unwrap();
        assert_eq!(decoded, req);

        let profile = UserProfileDto {
            id: UserId::new("usr_alice"),
            username: "alice".into(),
            display_name: "Alice Rivera".into(),
            email: Some("alice@example.com".into()),
            role: ServerRole::Owner,
            auth_mode: AuthMode::OAuth2Embedded,
            scopes: vec![OAuthScope::VaultsRead, OAuthScope::AdminUsers],
            vault_permissions: BTreeMap::from([(VaultId::new("demo"), VaultPermission::Admin)]),
            created_at: Some(sample_time()),
        };
        let decoded_profile: UserProfileDto =
            serde_json::from_str(&serde_json::to_string(&profile).unwrap()).unwrap();
        assert_eq!(decoded_profile, profile);
    }
}
