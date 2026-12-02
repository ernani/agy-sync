use agy_sync::discovery::{normalize_project_path, path_to_file_uri};
use agy_sync::engine::{run_engine, EngineConfig, SessionAction, SyncMode};
use agy_sync::harnesses::HarnessKind;
use agy_sync::index_merge::ensure_summary_db_schema;
use agy_sync::protobuf::{encode_varint, ProtobufSummariesMap};
use agy_sync::transport::RemoteEndpoint;
use rusqlite::{params, Connection};
use std::fs;
use std::path::Path;
use tempfile::TempDir;

fn create_proto_blob_with_uri(uri: &str) -> Vec<u8> {
    let mut out = Vec::new();
    encode_varint(0x0a, &mut out);
    encode_varint(uri.len() as u64, &mut out);
    out.extend_from_slice(uri.as_bytes());
    out
}

fn create_conversation_db(db_path: &Path, uri: &str) {
    if let Some(p) = db_path.parent() {
        fs::create_dir_all(p).unwrap();
    }
    let conn = Connection::open(db_path).unwrap();
    conn.execute_batch(
        "CREATE TABLE trajectory_metadata_blob (id text PRIMARY KEY, data blob);
         CREATE TABLE steps (idx integer PRIMARY KEY, metadata blob, step_payload blob);",
    )
    .unwrap();
    let blob = create_proto_blob_with_uri(uri);
    conn.execute(
        "INSERT INTO trajectory_metadata_blob (id, data) VALUES ('main', ?1)",
        params![blob],
    )
    .unwrap();
}

fn read_trajectory_metadata_blob(db_path: &Path) -> Vec<u8> {
    let conn = Connection::open(db_path).unwrap();
    conn.query_row(
        "SELECT data FROM trajectory_metadata_blob WHERE id = 'main'",
        [],
        |r| r.get(0),
    )
    .unwrap()
}

#[test]
fn test_bidirectional_sync_mac_and_remote_end_to_end() {
    let tmp = TempDir::new().unwrap();
    let mac_home_dir = tmp.path().join("Users/alice");
    let remote_home_dir = tmp.path().join("home/remote/alice");

    fs::create_dir_all(&mac_home_dir).unwrap();
    fs::create_dir_all(&remote_home_dir).unwrap();

    let mac_home = normalize_project_path(&mac_home_dir)
        .to_string_lossy()
        .to_string();
    let remote_home = normalize_project_path(&remote_home_dir)
        .to_string_lossy()
        .to_string();

    let mac_proj = Path::new(&mac_home).join("Documents/projects/super-app");
    let remote_proj = Path::new(&remote_home).join("Documents/projects/super-app");
    fs::create_dir_all(&mac_proj).unwrap();
    fs::create_dir_all(&remote_proj).unwrap();

    // Workspace files on each side
    fs::write(mac_proj.join("mac_feature.rs"), b"pub fn mac() {}").unwrap();
    fs::write(remote_proj.join("remote_feature.rs"), b"pub fn remote() {}").unwrap();

    let mac_agy = Path::new(&mac_home).join(".gemini/antigravity");
    let remote_agy = Path::new(&remote_home).join(".gemini/antigravity");
    fs::create_dir_all(&mac_agy).unwrap();
    fs::create_dir_all(&remote_agy).unwrap();

    let mac_proj_uri = path_to_file_uri(&mac_proj);
    let remote_proj_uri = path_to_file_uri(&remote_proj);

    let s1 = "11111111-1111-1111-1111-111111111111"; // Newer on Mac (20 steps)
    let s1_sub = "11111111-2222-3333-4444-555555555555"; // Subagent of S1 on Mac (6 steps)
    let s2 = "22222222-2222-2222-2222-222222222222"; // Older on Mac (5 steps), Newer on Remote (18 steps)
    let s3 = "33333333-3333-3333-3333-333333333333"; // Only on Remote (12 steps)
    let mac_other = "aaaaaaaa-0000-0000-0000-000000000000"; // Unrelated Mac project
    let remote_other = "bbbbbbbb-0000-0000-0000-000000000000"; // Unrelated Remote project

    // Populate Mac conversation_summaries.db & agyhub_summaries_proto.pb
    {
        let conn = Connection::open(mac_agy.join("conversation_summaries.db")).unwrap();
        ensure_summary_db_schema(&conn).unwrap();
        let blob_mac = create_proto_blob_with_uri(&mac_proj_uri);
        let blob_other = create_proto_blob_with_uri(&format!("file://{}/other", mac_home));

        conn.execute(
            "INSERT INTO conversation_summaries (conversation_id, title, step_count, last_modified_time, workspace_uris, parent_conversation_id, last_user_input_time, raw_summary)
             VALUES (?1, 'S1 Root', 20, '2026-10-10 01:00:00Z', ?2, '', '2026-10-10 01:00:00Z', ?3)",
            params![s1, format!("[\"{}\"]", mac_proj_uri), blob_mac],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO conversation_summaries (conversation_id, title, step_count, last_modified_time, workspace_uris, parent_conversation_id, last_user_input_time, raw_summary)
             VALUES (?1, 'S1 Subagent', 6, '2026-10-10 01:01:00Z', ?2, ?3, '2026-10-10 01:01:00Z', ?4)",
            params![s1_sub, format!("[\"{}\"]", mac_proj_uri), s1, blob_mac],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO conversation_summaries (conversation_id, title, step_count, last_modified_time, workspace_uris, parent_conversation_id, last_user_input_time, raw_summary)
             VALUES (?1, 'S2 Old', 5, '2026-10-09 10:00:00Z', ?2, '', '2026-10-09 10:00:00Z', ?3)",
            params![s2, format!("[\"{}\"]", mac_proj_uri), blob_mac],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO conversation_summaries (conversation_id, title, step_count, last_modified_time, workspace_uris, parent_conversation_id, last_user_input_time, raw_summary)
             VALUES (?1, 'Mac Other', 30, '2026-10-09 10:00:00Z', ?2, '', '2026-10-09 10:00:00Z', ?3)",
            params![mac_other, format!("[\"file://{}/other\"]", mac_home), blob_other],
        )
        .unwrap();

        let mut pb = ProtobufSummariesMap::new();
        pb.upsert(s1.to_string(), blob_mac.clone());
        pb.upsert(s1_sub.to_string(), blob_mac.clone());
        pb.upsert(s2.to_string(), blob_mac.clone());
        pb.upsert(mac_other.to_string(), blob_other);
        pb.save_to_path(&mac_agy.join("agyhub_summaries_proto.pb"))
            .unwrap();

        create_conversation_db(
            &mac_agy.join(format!("conversations/{}.db", s1)),
            &mac_proj_uri,
        );
        create_conversation_db(
            &mac_agy.join(format!("conversations/{}.db", s1_sub)),
            &mac_proj_uri,
        );
        create_conversation_db(
            &mac_agy.join(format!("conversations/{}.db", s2)),
            &mac_proj_uri,
        );
        fs::create_dir_all(mac_agy.join(format!("brain/{}/scratch", s1))).unwrap();
        fs::write(
            mac_agy.join(format!("brain/{}/plan.md", s1)),
            b"# S1 Plan on Mac",
        )
        .unwrap();
        fs::create_dir_all(mac_agy.join("annotations")).unwrap();
        fs::write(
            mac_agy.join(format!("annotations/{}.pbtxt", s1)),
            b"title:\"S1 Root\"",
        )
        .unwrap();
    }

    // Populate Remote conversation_summaries.db & agyhub_summaries_proto.pb
    {
        let conn = Connection::open(remote_agy.join("conversation_summaries.db")).unwrap();
        ensure_summary_db_schema(&conn).unwrap();
        let blob_rt = create_proto_blob_with_uri(&remote_proj_uri);
        let blob_other = create_proto_blob_with_uri(&format!("file://{}/rt_other", remote_home));

        conn.execute(
            "INSERT INTO conversation_summaries (conversation_id, title, step_count, last_modified_time, workspace_uris, parent_conversation_id, last_user_input_time, raw_summary)
             VALUES (?1, 'S2 Updated on Remote', 18, '2026-10-10 02:00:00Z', ?2, '', '2026-10-10 02:00:00Z', ?3)",
            params![s2, format!("[\"{}\"]", remote_proj_uri), blob_rt],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO conversation_summaries (conversation_id, title, step_count, last_modified_time, workspace_uris, parent_conversation_id, last_user_input_time, raw_summary)
             VALUES (?1, 'S3 Remote Exclusive', 12, '2026-10-10 02:30:00Z', ?2, '', '2026-10-10 02:30:00Z', ?3)",
            params![s3, format!("[\"{}\"]", remote_proj_uri), blob_rt],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO conversation_summaries (conversation_id, title, step_count, last_modified_time, workspace_uris, parent_conversation_id, last_user_input_time, raw_summary)
             VALUES (?1, 'Remote Other', 50, '2026-10-10 02:30:00Z', ?2, '', '2026-10-10 02:30:00Z', ?3)",
            params![remote_other, format!("[\"file://{}/rt_other\"]", remote_home), blob_other],
        )
        .unwrap();

        let mut pb = ProtobufSummariesMap::new();
        pb.upsert(s2.to_string(), blob_rt.clone());
        pb.upsert(s3.to_string(), blob_rt.clone());
        pb.upsert(remote_other.to_string(), blob_other);
        pb.save_to_path(&remote_agy.join("agyhub_summaries_proto.pb"))
            .unwrap();

        create_conversation_db(
            &remote_agy.join(format!("conversations/{}.db", s2)),
            &remote_proj_uri,
        );
        create_conversation_db(
            &remote_agy.join(format!("conversations/{}.db", s3)),
            &remote_proj_uri,
        );
        fs::create_dir_all(remote_agy.join(format!("brain/{}", s2))).unwrap();
        fs::write(
            remote_agy.join(format!("brain/{}/walkthrough.md", s2)),
            b"# S2 Walkthrough from Remote",
        )
        .unwrap();
        fs::create_dir_all(remote_agy.join(format!("brain/{}", s3))).unwrap();
        fs::write(
            remote_agy.join(format!("brain/{}/spec.md", s3)),
            b"# S3 Spec from Remote",
        )
        .unwrap();
    }

    // Run bidirectional Sync Engine
    let config = EngineConfig {
        mode: SyncMode::Sync,
        project_path: mac_proj.clone(),
        local_home: mac_home.clone(),
        local_gemini_dir: Path::new(&mac_home).join(".gemini"),
        selected_harnesses: vec![HarnessKind::Agy20],
        endpoint: Some(RemoteEndpoint::LocalRoot {
            root_home: Path::new(&remote_home).to_path_buf(),
        }),
        no_remap: false,
        deep_remap: false,
        dry_run: false,
        delete: false,
        include_build_dirs: false,
        extra_excludes: vec![],
    };

    let report = run_engine(&config).unwrap();

    // Verify reconciliation decisions
    assert_eq!(
        report.session_actions.get(s1),
        Some(&SessionAction::PushToRemote)
    );
    assert_eq!(
        report.session_actions.get(s1_sub),
        Some(&SessionAction::PushToRemote)
    );
    assert_eq!(
        report.session_actions.get(s2),
        Some(&SessionAction::PullToLocal)
    );
    assert_eq!(
        report.session_actions.get(s3),
        Some(&SessionAction::PullToLocal)
    );

    // Verify step delta details in harness report
    let hr = &report.harness_reports[0];
    let s2_pulled = hr
        .pulled_sessions
        .iter()
        .find(|d| d.conversation_id == s2)
        .unwrap();
    assert_eq!(s2_pulled.before_steps, 5);
    assert_eq!(s2_pulled.after_steps, 18);

    // 1. Verify workspace files synced bidirectionally
    assert!(mac_proj.join("remote_feature.rs").exists());
    assert!(remote_proj.join("mac_feature.rs").exists());

    // 2. Verify brain & annotation files synced
    assert!(remote_agy.join(format!("brain/{}/plan.md", s1)).exists());
    assert!(remote_agy
        .join(format!("annotations/{}.pbtxt", s1))
        .exists());
    assert!(mac_agy
        .join(format!("brain/{}/walkthrough.md", s2))
        .exists());
    assert!(mac_agy.join(format!("brain/{}/spec.md", s3)).exists());

    // 3. Verify per-conversation SQLite trajectory_metadata_blob was remapped on both sides!
    assert_eq!(
        read_trajectory_metadata_blob(&remote_agy.join(format!("conversations/{}.db", s1))),
        create_proto_blob_with_uri(&remote_proj_uri)
    );
    assert_eq!(
        read_trajectory_metadata_blob(&mac_agy.join(format!("conversations/{}.db", s3))),
        create_proto_blob_with_uri(&mac_proj_uri)
    );

    // 4. Verify global conversation_summaries.db and agyhub_summaries_proto.pb on both sides
    let mac_conn = Connection::open(mac_agy.join("conversation_summaries.db")).unwrap();
    let (s2_mac_steps, s2_mac_ws): (i64, String) = mac_conn
        .query_row(
            "SELECT step_count, workspace_uris FROM conversation_summaries WHERE conversation_id = ?1",
            params![s2],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(s2_mac_steps, 18);
    assert_eq!(s2_mac_ws, format!("[\"{}\"]", mac_proj_uri));

    // Unrelated Mac session still intact
    let other_mac_count: i64 = mac_conn
        .query_row(
            "SELECT COUNT(*) FROM conversation_summaries WHERE conversation_id = ?1",
            params![mac_other],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(other_mac_count, 1);

    let rt_conn = Connection::open(remote_agy.join("conversation_summaries.db")).unwrap();
    let (s1_rt_steps, s1_rt_ws): (i64, String) = rt_conn
        .query_row(
            "SELECT step_count, workspace_uris FROM conversation_summaries WHERE conversation_id = ?1",
            params![s1],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(s1_rt_steps, 20);
    assert_eq!(s1_rt_ws, format!("[\"{}\"]", remote_proj_uri));

    // Unrelated Remote session still intact
    let other_rt_count: i64 = rt_conn
        .query_row(
            "SELECT COUNT(*) FROM conversation_summaries WHERE conversation_id = ?1",
            params![remote_other],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(other_rt_count, 1);

    // 5. Run a second consecutive sync (InSyncDeltaCheck) and verify per-conversation DB blobs
    //    do NOT ping-pong or clobber local $HOME URIs with remote $HOME URIs!
    let report2 = run_engine(&config).unwrap();
    assert_eq!(
        report2.session_actions.get(s1),
        Some(&SessionAction::InSyncDeltaCheck)
    );
    assert_eq!(
        read_trajectory_metadata_blob(&mac_agy.join(format!("conversations/{}.db", s1))),
        create_proto_blob_with_uri(&mac_proj_uri)
    );
    assert_eq!(
        read_trajectory_metadata_blob(&remote_agy.join(format!("conversations/{}.db", s1))),
        create_proto_blob_with_uri(&remote_proj_uri)
    );

    // 6. Verify running sync directly on $HOME is rejected with an error
    let mut bad_home_cfg = config.clone();
    bad_home_cfg.project_path = Path::new(&mac_home).to_path_buf();
    assert!(run_engine(&bad_home_cfg).is_err());
}

#[test]
fn test_multi_harness_sync_agy20_plugins_and_legacy_cli() {
    let tmp = TempDir::new().unwrap();
    let mac_home_dir = tmp.path().join("Users/bob");
    let remote_home_dir = tmp.path().join("home/remote/bob");

    fs::create_dir_all(&mac_home_dir).unwrap();
    fs::create_dir_all(&remote_home_dir).unwrap();

    let mac_home = normalize_project_path(&mac_home_dir)
        .to_string_lossy()
        .to_string();
    let remote_home = normalize_project_path(&remote_home_dir)
        .to_string_lossy()
        .to_string();

    let mac_proj = Path::new(&mac_home).join("Documents/projects/vscode-app");
    let remote_proj = Path::new(&remote_home).join("Documents/projects/vscode-app");
    fs::create_dir_all(&mac_proj).unwrap();
    fs::create_dir_all(&remote_proj).unwrap();
    fs::write(mac_proj.join("index.ts"), b"console.log('hello');").unwrap();

    let mac_gemini = Path::new(&mac_home).join(".gemini");
    let remote_gemini = Path::new(&remote_home).join(".gemini");
    let mac_agy20 = mac_gemini.join("antigravity");
    let remote_agy20 = remote_gemini.join("antigravity");
    fs::create_dir_all(&mac_agy20).unwrap();
    fs::create_dir_all(&remote_agy20).unwrap();

    let mac_proj_uri = format!("file://{}", mac_proj.display());
    let proj_uuid = "4215a0cc-24dd-463a-b752-559132119263";
    let conv_vscode = "77777777-8888-9999-aaaa-bbbbbbbbbbbb";

    // 1. Register project in ~/.gemini/config/projects/<proj_uuid>.json on Mac
    let cfg_dir = mac_gemini.join("config/projects");
    fs::create_dir_all(&cfg_dir).unwrap();
    let cfg_json = serde_json::json!({
        "id": proj_uuid,
        "name": "vscode-app",
        "projectResources": {
            "resources": [
                { "folderUri": mac_proj_uri }
            ]
        }
    });
    fs::write(
        cfg_dir.join(format!("{}.json", proj_uuid)),
        serde_json::to_string_pretty(&cfg_json).unwrap(),
    )
    .unwrap();

    // 2. Create a session in ~/.gemini/antigravity where workspace_uris is empty ("[]")
    //    and correlation relies on project_id == proj_uuid, plus agyhub_summaries_proto.pb!
    {
        let conn = Connection::open(mac_agy20.join("conversation_summaries.db")).unwrap();
        ensure_summary_db_schema(&conn).unwrap();
        let blob_mac = create_proto_blob_with_uri(&mac_proj_uri);
        conn.execute(
            "INSERT INTO conversation_summaries (conversation_id, title, step_count, last_modified_time, workspace_uris, project_id, last_user_input_time, raw_summary)
             VALUES (?1, 'VS Code Plugin Session', 14, '2026-10-10 03:00:00Z', '[]', ?2, '2026-10-10 03:00:00Z', ?3)",
            params![conv_vscode, proj_uuid, blob_mac],
        )
        .unwrap();

        let mut pb = ProtobufSummariesMap::new();
        pb.upsert(conv_vscode.to_string(), blob_mac);
        pb.save_to_path(&mac_agy20.join("agyhub_summaries_proto.pb"))
            .unwrap();

        create_conversation_db(
            &mac_agy20.join(format!("conversations/{}.db", conv_vscode)),
            &mac_proj_uri,
        );
    }

    // 3. Create legacy gemini-cli state on Remote to pull into Mac
    {
        let r_projects_json = serde_json::json!({
            "projects": {
                remote_proj.to_string_lossy().to_string(): "vscode-app-slug"
            }
        });
        fs::write(
            remote_gemini.join("projects.json"),
            serde_json::to_string_pretty(&r_projects_json).unwrap(),
        )
        .unwrap();
        let r_hist = remote_gemini.join("history/vscode-app-slug");
        fs::create_dir_all(&r_hist).unwrap();
        fs::write(
            r_hist.join(".project_root"),
            remote_proj.to_string_lossy().as_bytes(),
        )
        .unwrap();
    }

    let config = EngineConfig {
        mode: SyncMode::Sync,
        project_path: mac_proj.clone(),
        local_home: mac_home.clone(),
        local_gemini_dir: mac_gemini.clone(),
        selected_harnesses: vec![
            HarnessKind::Agy20,
            HarnessKind::AgyIdePlugins,
            HarnessKind::GeminiCliLegacy,
        ],
        endpoint: Some(RemoteEndpoint::LocalRoot {
            root_home: Path::new(&remote_home).to_path_buf(),
        }),
        no_remap: false,
        deep_remap: false,
        dry_run: false,
        delete: false,
        include_build_dirs: false,
        extra_excludes: vec![],
    };

    let report = run_engine(&config).unwrap();
    assert!(report.pushed_cids.contains(conv_vscode));

    // Verify Agy 2.0 conversation_summaries.db and agyhub_summaries_proto.pb on Remote
    let r_conn = Connection::open(remote_agy20.join("conversation_summaries.db")).unwrap();
    let r_steps: i64 = r_conn
        .query_row(
            "SELECT step_count FROM conversation_summaries WHERE conversation_id = ?1",
            params![conv_vscode],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(r_steps, 14);
    assert!(remote_agy20.join("agyhub_summaries_proto.pb").exists());

    // Verify config/projects/<proj_uuid>.json was synced and remapped on Remote
    let r_cfg_content =
        fs::read_to_string(remote_gemini.join(format!("config/projects/{}.json", proj_uuid)))
            .unwrap();
    assert!(r_cfg_content.contains(&remote_home));
    assert!(!r_cfg_content.contains(&mac_home));

    // Verify legacy gemini-cli history and projects.json were pulled to Mac and remapped
    let m_pr = fs::read_to_string(mac_gemini.join("history/vscode-app-slug/.project_root")).unwrap();
    assert!(m_pr.contains(&mac_home));
    assert!(!m_pr.contains(&remote_home));
    assert!(remote_agy20.join("settings.json").exists());
    assert!(remote_agy20.join("antigravity_state.pbtxt").exists());
}

#[test]
fn test_custom_harness_quarantine_title_preservation_and_agy20_proto_guard() {
    use agy_sync::harnesses::{migrate_project_between_local_harnesses, PlacementMode};
    use agy_sync::index_merge::{ensure_summary_db_schema, export_project_manifest, merge_project_manifest};
    use agy_sync::protobuf::ProtobufSummariesMap;

    let tmp = tempfile::tempdir().unwrap();
    let local_home_raw = tmp.path().join("Users/alice");
    let remote_home_raw = tmp.path().join("home/alice_vm");
    fs::create_dir_all(&local_home_raw).unwrap();
    fs::create_dir_all(&remote_home_raw).unwrap();
    let local_home = normalize_project_path(&local_home_raw);
    let remote_home = normalize_project_path(&remote_home_raw);

    let local_proj = local_home.join("Projects/clean-app");
    let remote_proj = remote_home.join("Projects/clean-app");
    fs::create_dir_all(&local_proj).unwrap();
    fs::create_dir_all(&remote_proj).unwrap();

    let local_gemini = local_home.join(".gemini");
    let remote_gemini = remote_home.join(".gemini");
    fs::create_dir_all(remote_gemini.join("antigravity")).unwrap();

    // Local has a custom session directory `workstation_box` that does NOT exist on Remote
    let local_custom = local_gemini.join("workstation_box");
    fs::create_dir_all(local_custom.join("conversations")).unwrap();
    let cid = "11111111-2222-4333-8444-555555555555";
    let local_uri = path_to_file_uri(&local_proj);
    create_conversation_db(
        &local_custom.join(format!("conversations/{}.db", cid)),
        &local_uri,
    );
    {
        let conn = Connection::open(local_custom.join("conversation_summaries.db")).unwrap();
        ensure_summary_db_schema(&conn).unwrap();
        conn.execute(
            "INSERT INTO conversation_summaries (conversation_id, title, preview, step_count, last_modified_time, workspace_uris, app_data_dir)
             VALUES (?1, 'Titled Architecture Session', 'Preview text', 10, '2026-11-10T01:00:00Z', ?2, 'workstation_box')",
            params![cid, format!("[\"{}\"]", local_uri)],
        )
        .unwrap();
        let mut pb = ProtobufSummariesMap::default();
        pb.upsert(cid.to_string(), create_proto_blob_with_uri(&local_uri));
        pb.save_to_path(&local_custom.join("workstation_summaries_proto.pb"))
            .unwrap();
    }

    // 1. Migrate from `workstation_box` into fresh `antigravity` on Local:
    //    must write `agyhub_summaries_proto.pb` (NOT `workstation_summaries_proto.pb`) + `settings.json` + `antigravity_state.pbtxt`
    let local_agy20 = local_gemini.join("antigravity");
    migrate_project_between_local_harnesses(
        &local_gemini,
        &local_custom,
        &local_agy20,
        &local_proj,
        &local_proj,
        PlacementMode::CoexistInBoth,
        false,
        false,
    )
    .unwrap();

    assert!(local_agy20.join("agyhub_summaries_proto.pb").exists());
    assert!(!local_agy20.join("workstation_summaries_proto.pb").exists());
    assert!(local_agy20.join("settings.json").exists());
    assert!(local_agy20.join("antigravity_state.pbtxt").exists());

    // 2. Verify empty incoming title never clobbers existing non-empty title
    {
        let mut cids = std::collections::BTreeSet::new();
        cids.insert(cid.to_string());
        let mut manifest = export_project_manifest(&local_agy20, &cids, None).unwrap();
        manifest.summaries[0].title = String::new();
        manifest.summaries[0].step_count = 12;
        merge_project_manifest(&local_agy20, &manifest, false).unwrap();

        let conn = Connection::open(local_agy20.join("conversation_summaries.db")).unwrap();
        let preserved_title: String = conn
            .query_row(
                "SELECT title FROM conversation_summaries WHERE conversation_id = ?1",
                params![cid],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(preserved_title, "Titled Architecture Session");
    }

    // 3. Syncing to external Remote where `workstation_box` does not exist MUST quarantine/skip `workstation_box`
    let cfg = EngineConfig {
        mode: SyncMode::Sync,
        project_path: local_proj,
        local_home: local_home.to_string_lossy().to_string(),
        local_gemini_dir: local_gemini,
        selected_harnesses: vec![
            HarnessKind::CustomSessionDir("workstation_box".to_string()),
            HarnessKind::Agy20,
        ],
        endpoint: Some(RemoteEndpoint::LocalRoot {
            root_home: remote_home.clone(),
        }),
        no_remap: false,
        deep_remap: false,
        dry_run: false,
        delete: false,
        include_build_dirs: false,
        extra_excludes: vec![],
    };

    run_engine(&cfg).unwrap();
    assert!(
        !remote_gemini.join("workstation_box").exists(),
        "Custom harness absent on remote must never be created on external remote"
    );
    assert!(remote_gemini.join("antigravity/agyhub_summaries_proto.pb").exists());
    let r_settings = fs::read_to_string(remote_gemini.join("antigravity/settings.json")).unwrap();
    assert!(r_settings.contains(&remote_proj.to_string_lossy().to_string()));
}

#[test]
fn test_global_catalog_skills_plugins_version_diff_quarantine_and_actions() {
    use agy_sync::catalog::{
        build_catalog_plan, execute_catalog_action, scan_catalog_at_home, CatalogAction,
        CatalogCategory, CatalogDiffStatus,
    };
    use agy_sync::transport::probe_remote;
    use std::collections::BTreeSet;

    let tmp = tempfile::tempdir().unwrap();
    let local_home = tmp.path().join("Users/dev");
    let remote_home = tmp.path().join("home/dev");
    fs::create_dir_all(local_home.join(".gemini/antigravity")).unwrap();
    fs::create_dir_all(local_home.join(".gemini/workstation_only")).unwrap();
    fs::create_dir_all(remote_home.join(".gemini/antigravity")).unwrap();

    // 1. Identical skill (with different $HOME strings inside)
    let l_id = local_home.join(".agents/skills/open-graph");
    let r_id = remote_home.join(".agents/skills/open-graph");
    fs::create_dir_all(&l_id).unwrap();
    fs::create_dir_all(&r_id).unwrap();
    fs::write(
        l_id.join("SKILL.md"),
        format!("---\nname: open-graph\n---\nPath: {}/tools\n", local_home.display()),
    )
    .unwrap();
    fs::write(
        r_id.join("SKILL.md"),
        format!("---\nname: open-graph\n---\nPath: {}/tools\n", remote_home.display()),
    )
    .unwrap();

    // 2. Semver LocalNewer skill (`1.13.0` on Local vs `1.4.0` on Remote)
    let l_adk = local_home.join(".agents/skills/adk-deploy");
    let r_adk = remote_home.join(".agents/skills/adk-deploy");
    fs::create_dir_all(&l_adk).unwrap();
    fs::create_dir_all(&r_adk).unwrap();
    fs::write(l_adk.join("SKILL.md"), "---\nversion: 1.13.0\n---\nNewer ADK\n").unwrap();
    fs::write(r_adk.join("SKILL.md"), "---\nversion: 1.4.0\n---\nOlder ADK\n").unwrap();

    // 3. Semver RemoteNewer plugin (`2.1.0` on Remote vs `2.0.0` on Local)
    let l_plug = local_home.join(".gemini/config/plugins/web-helper");
    let r_plug = remote_home.join(".gemini/config/plugins/web-helper");
    fs::create_dir_all(&l_plug).unwrap();
    fs::create_dir_all(&r_plug).unwrap();
    fs::write(l_plug.join("plugin.json"), "{\"version\": \"2.0.0\"}\n").unwrap();
    fs::write(r_plug.join("plugin.json"), "{\"version\": \"2.1.0\"}\n").unwrap();

    // 4. Quarantined internal skill referencing `/.gemini/workstation_only/` (absent on Remote)
    let l_priv = local_home.join(".agents/skills/internal-radar");
    fs::create_dir_all(&l_priv).unwrap();
    fs::write(
        l_priv.join("SKILL.md"),
        "Reads ~/.gemini/workstation_only/conversation_summaries.db directly\n".replace(
            "~/.gemini/",
            &format!("{}/.gemini/", local_home.display()),
        ),
    )
    .unwrap();

    // 5. Superseded prefixed skill (`legacy-autoloop` on Remote vs newer `autoloop` on Local)
    let r_old = remote_home.join(".agents/skills/legacy-autoloop");
    let l_new = local_home.join(".agents/skills/autoloop");
    fs::create_dir_all(&r_old).unwrap();
    fs::write(r_old.join("SKILL.md"), "Old prefixed\n").unwrap();
    fs::create_dir_all(&l_new).unwrap();
    fs::write(l_new.join("SKILL.md"), "New unprefixed\n").unwrap();

    // 6. External symlink outside $HOME (e.g., network/FUSE monorepo mount) must be detected & quarantined
    //    via lstat without dereferencing or walking the external target
    #[cfg(unix)]
    {
        fs::create_dir_all(remote_home.join(".gemini/config/plugins")).unwrap();
        std::os::unix::fs::symlink(
            "/nonexistent_fuse_depot/src/plugins/host-bound-plugin",
            remote_home.join(".gemini/config/plugins/host-bound-plugin"),
        )
        .unwrap();
    }

    let cats = CatalogCategory::parse_filter_list(&[]).unwrap();
    let l_items = scan_catalog_at_home(&local_home, &cats).unwrap();
    let r_items = scan_catalog_at_home(&remote_home, &cats).unwrap();

    let mut l_subs = BTreeSet::new();
    l_subs.insert("antigravity".to_string());
    l_subs.insert("workstation_only".to_string());
    let mut r_subs = BTreeSet::new();
    r_subs.insert("antigravity".to_string());

    let plan = build_catalog_plan(&l_items, &r_items, &l_subs, &r_subs, &BTreeSet::new(), false);

    let find_entry = |name: &str| plan.iter().find(|e| e.name == name).unwrap();
    assert_eq!(find_entry("open-graph").status, CatalogDiffStatus::Identical);
    assert_eq!(find_entry("adk-deploy").status, CatalogDiffStatus::LocalNewer);
    assert_eq!(
        find_entry("adk-deploy").suggested_action,
        CatalogAction::KeepLocalPush
    );
    assert_eq!(find_entry("web-helper").status, CatalogDiffStatus::RemoteNewer);
    assert_eq!(
        find_entry("web-helper").suggested_action,
        CatalogAction::KeepRemotePull
    );
    assert!(find_entry("internal-radar").quarantined);
    assert_eq!(
        find_entry("internal-radar").suggested_action,
        CatalogAction::KeepAsIs
    );
    assert_eq!(
        find_entry("legacy-autoloop").superseded_by.as_deref(),
        Some("autoloop")
    );
    assert_eq!(
        find_entry("legacy-autoloop").suggested_action,
        CatalogAction::RemoveRemoteOnly
    );
    #[cfg(unix)]
    {
        let ext_plug = find_entry("host-bound-plugin");
        assert!(ext_plug.quarantined);
        assert_eq!(ext_plug.suggested_action, CatalogAction::KeepAsIs);
        assert!(ext_plug.remote.as_ref().unwrap().is_external_symlink);
        assert_eq!(ext_plug.remote.as_ref().unwrap().file_count, 0);
    }

    // Execute KeepLocalPush, KeepRemotePull, and RemoveRemoteOnly
    let ep = RemoteEndpoint::LocalRoot {
        root_home: remote_home.clone(),
    };
    let probe = probe_remote(&ep, &local_home.to_string_lossy(), &local_home).unwrap();

    execute_catalog_action(
        find_entry("adk-deploy"),
        CatalogAction::KeepLocalPush,
        &local_home,
        &probe,
        false,
    )
    .unwrap();
    assert!(
        fs::read_to_string(r_adk.join("SKILL.md"))
            .unwrap()
            .contains("1.13.0")
    );

    execute_catalog_action(
        find_entry("web-helper"),
        CatalogAction::KeepRemotePull,
        &local_home,
        &probe,
        false,
    )
    .unwrap();
    assert!(
        fs::read_to_string(l_plug.join("plugin.json"))
            .unwrap()
            .contains("2.1.0")
    );

    execute_catalog_action(
        find_entry("legacy-autoloop"),
        CatalogAction::RemoveRemoteOnly,
        &local_home,
        &probe,
        false,
    )
    .unwrap();
    assert!(!r_old.exists());
}

fn create_conversation_db_with_steps(db_path: &Path, uri: &str, step_count: i64, marker: &str) {
    create_conversation_db(db_path, uri);
    let conn = Connection::open(db_path).unwrap();
    for i in 1..=step_count {
        conn.execute(
            "INSERT INTO steps (idx, metadata, step_payload) VALUES (?1, ?2, ?3)",
            params![i, marker.as_bytes(), marker.as_bytes()],
        )
        .unwrap();
    }
}

fn count_db_steps_and_marker(db_path: &Path) -> (i64, String) {
    let conn = Connection::open(db_path).unwrap();
    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM steps", [], |r| r.get(0))
        .unwrap();
    let payload: Vec<u8> = conn
        .query_row("SELECT step_payload FROM steps WHERE idx = 1", [], |r| {
            r.get(0)
        })
        .unwrap();
    (count, String::from_utf8_lossy(&payload).to_string())
}

fn set_file_mtime_secs_ago(path: &Path, secs_ago: u64) {
    use std::time::{Duration, SystemTime};
    let target = SystemTime::now() - Duration::from_secs(secs_ago);
    let file = fs::OpenOptions::new().write(true).open(path).unwrap();
    file.set_modified(target).unwrap();
}

#[test]
fn test_split_brain_authoritative_db_overwrite_and_backup() {
    let tmp = TempDir::new().unwrap();
    let mac_home_dir = tmp.path().join("Users/alice");
    let remote_home_dir = tmp.path().join("home/remote/alice");
    fs::create_dir_all(&mac_home_dir).unwrap();
    fs::create_dir_all(&remote_home_dir).unwrap();

    let mac_home = normalize_project_path(&mac_home_dir)
        .to_string_lossy()
        .to_string();
    let remote_home = normalize_project_path(&remote_home_dir)
        .to_string_lossy()
        .to_string();

    let mac_proj = Path::new(&mac_home).join("Documents/projects/split-brain-app");
    let remote_proj = Path::new(&remote_home).join("Documents/projects/split-brain-app");
    fs::create_dir_all(&mac_proj).unwrap();
    fs::create_dir_all(&remote_proj).unwrap();

    let mac_agy = Path::new(&mac_home).join(".gemini/antigravity");
    let remote_agy = Path::new(&remote_home).join(".gemini/antigravity");
    fs::create_dir_all(&mac_agy).unwrap();
    fs::create_dir_all(&remote_agy).unwrap();

    let mac_uri = path_to_file_uri(&mac_proj);
    let remote_uri = path_to_file_uri(&remote_proj);

    // 1. cid_pull: Remote wins (50 steps @ older 2026-11-22) vs Local diverged (20 steps @ newer 2026-11-30)
    let cid_pull = "55555555-aaaa-4bbb-8ccc-111111111111";
    // 2. cid_push: Local wins (60 steps @ older 2026-11-20) vs Remote diverged (25 steps @ newer 2026-11-29)
    let cid_push = "66666666-dddd-4eee-8fff-222222222222";

    // Populate Local
    {
        let conn = Connection::open(mac_agy.join("conversation_summaries.db")).unwrap();
        ensure_summary_db_schema(&conn).unwrap();
        let blob_mac = create_proto_blob_with_uri(&mac_uri);

        conn.execute(
            "INSERT INTO conversation_summaries (conversation_id, title, step_count, last_modified_time, workspace_uris, parent_conversation_id, last_user_input_time, raw_summary)
             VALUES (?1, 'Split Brain Pull', 20, '2026-11-30 10:00:00Z', ?2, '', '2026-11-30 10:00:00Z', ?3)",
            params![cid_pull, format!("[\"{}\"]", mac_uri), blob_mac],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO conversation_summaries (conversation_id, title, step_count, last_modified_time, workspace_uris, parent_conversation_id, last_user_input_time, raw_summary)
             VALUES (?1, 'Split Brain Push', 60, '2026-11-20 10:00:00Z', ?2, '', '2026-11-20 10:00:00Z', ?3)",
            params![cid_push, format!("[\"{}\"]", mac_uri), blob_mac],
        )
        .unwrap();

        let mut pb = ProtobufSummariesMap::new();
        pb.upsert(cid_pull.to_string(), blob_mac.clone());
        pb.upsert(cid_push.to_string(), blob_mac);
        pb.save_to_path(&mac_agy.join("agyhub_summaries_proto.pb"))
            .unwrap();

        let l_pull_db = mac_agy.join(format!("conversations/{}.db", cid_pull));
        create_conversation_db_with_steps(&l_pull_db, &mac_uri, 20, "LOCAL_STALE_20");
        let l_pull_logs = mac_agy.join(format!("brain/{}/.system_generated/logs", cid_pull));
        fs::create_dir_all(&l_pull_logs).unwrap();
        let l_pull_tr = l_pull_logs.join("transcript.jsonl");
        fs::write(&l_pull_tr, b"{\"step\":20,\"origin\":\"local_stale_20\"}\n").unwrap();
        fs::write(
            mac_agy.join(format!("brain/{}/local_note.md", cid_pull)),
            b"# Preserved local brain artifact\n",
        )
        .unwrap();
        // Force losing local files to have a NEWER mtime (10s ago)
        set_file_mtime_secs_ago(&l_pull_db, 10);
        set_file_mtime_secs_ago(&l_pull_tr, 10);

        let l_push_db = mac_agy.join(format!("conversations/{}.db", cid_push));
        create_conversation_db_with_steps(&l_push_db, &mac_uri, 60, "LOCAL_WIN_60");
        let l_push_logs = mac_agy.join(format!("brain/{}/.system_generated/logs", cid_push));
        fs::create_dir_all(&l_push_logs).unwrap();
        let l_push_tr = l_push_logs.join("transcript.jsonl");
        fs::write(&l_push_tr, b"{\"step\":60,\"origin\":\"local_win_60\"}\n").unwrap();
        // Force winning local files to have an OLDER mtime (7 days ago)
        set_file_mtime_secs_ago(&l_push_db, 86_400 * 7);
        set_file_mtime_secs_ago(&l_push_tr, 86_400 * 7);
    }

    // Populate Remote
    {
        let conn = Connection::open(remote_agy.join("conversation_summaries.db")).unwrap();
        ensure_summary_db_schema(&conn).unwrap();
        let blob_rt = create_proto_blob_with_uri(&remote_uri);

        conn.execute(
            "INSERT INTO conversation_summaries (conversation_id, title, step_count, last_modified_time, workspace_uris, parent_conversation_id, last_user_input_time, raw_summary)
             VALUES (?1, 'Split Brain Pull', 50, '2026-11-22 10:00:00Z', ?2, '', '2026-11-22 10:00:00Z', ?3)",
            params![cid_pull, format!("[\"{}\"]", remote_uri), blob_rt],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO conversation_summaries (conversation_id, title, step_count, last_modified_time, workspace_uris, parent_conversation_id, last_user_input_time, raw_summary)
             VALUES (?1, 'Split Brain Push', 25, '2026-11-29 10:00:00Z', ?2, '', '2026-11-29 10:00:00Z', ?3)",
            params![cid_push, format!("[\"{}\"]", remote_uri), blob_rt],
        )
        .unwrap();

        let mut pb = ProtobufSummariesMap::new();
        pb.upsert(cid_pull.to_string(), blob_rt.clone());
        pb.upsert(cid_push.to_string(), blob_rt);
        pb.save_to_path(&remote_agy.join("agyhub_summaries_proto.pb"))
            .unwrap();

        let r_pull_db = remote_agy.join(format!("conversations/{}.db", cid_pull));
        create_conversation_db_with_steps(&r_pull_db, &remote_uri, 50, "REMOTE_WIN_50");
        let r_pull_logs = remote_agy.join(format!("brain/{}/.system_generated/logs", cid_pull));
        fs::create_dir_all(&r_pull_logs).unwrap();
        let r_pull_tr = r_pull_logs.join("transcript.jsonl");
        fs::write(&r_pull_tr, b"{\"step\":50,\"origin\":\"remote_win_50\"}\n").unwrap();
        // Force winning remote files to have an OLDER mtime (7 days ago)
        set_file_mtime_secs_ago(&r_pull_db, 86_400 * 7);
        set_file_mtime_secs_ago(&r_pull_tr, 86_400 * 7);

        let r_push_db = remote_agy.join(format!("conversations/{}.db", cid_push));
        create_conversation_db_with_steps(&r_push_db, &remote_uri, 25, "REMOTE_STALE_25");
        let r_push_logs = remote_agy.join(format!("brain/{}/.system_generated/logs", cid_push));
        fs::create_dir_all(&r_push_logs).unwrap();
        let r_push_tr = r_push_logs.join("transcript.jsonl");
        fs::write(&r_push_tr, b"{\"step\":25,\"origin\":\"remote_stale_25\"}\n").unwrap();
        // Force losing remote files to have a NEWER mtime (10s ago)
        set_file_mtime_secs_ago(&r_push_db, 10);
        set_file_mtime_secs_ago(&r_push_tr, 10);
    }

    let config = EngineConfig {
        mode: SyncMode::Sync,
        project_path: mac_proj.clone(),
        local_home: mac_home.clone(),
        local_gemini_dir: Path::new(&mac_home).join(".gemini"),
        selected_harnesses: vec![HarnessKind::Agy20],
        endpoint: Some(RemoteEndpoint::LocalRoot {
            root_home: Path::new(&remote_home).to_path_buf(),
        }),
        no_remap: false,
        deep_remap: false,
        dry_run: false,
        delete: false,
        include_build_dirs: false,
        extra_excludes: vec![],
    };

    let report = run_engine(&config).unwrap();
    assert!(report.pulled_cids.contains(cid_pull));
    assert!(report.pushed_cids.contains(cid_push));

    // Verify PULL split-brain: Local DB overwritten with Remote's authoritative 50-step DB & remapped
    let l_pull_db = mac_agy.join(format!("conversations/{}.db", cid_pull));
    let (l_pull_count, l_pull_marker) = count_db_steps_and_marker(&l_pull_db);
    assert_eq!(l_pull_count, 50, "Authoritative Remote DB must overwrite newer-mtime stale Local DB");
    assert_eq!(l_pull_marker, "REMOTE_WIN_50");
    let l_pull_meta = String::from_utf8_lossy(&read_trajectory_metadata_blob(&l_pull_db)).to_string();
    assert!(l_pull_meta.contains(&mac_uri));
    assert!(!l_pull_meta.contains(&remote_uri));

    // Verify Local transcript matches winning Remote transcript while preserving extra local brain artifact
    let l_pull_tr = fs::read_to_string(
        mac_agy.join(format!("brain/{}/.system_generated/logs/transcript.jsonl", cid_pull)),
    )
    .unwrap();
    assert!(l_pull_tr.contains("remote_win_50"));
    assert!(mac_agy.join(format!("brain/{}/local_note.md", cid_pull)).is_file());

    // Verify Local split-brain backup preserved the losing 20-step DB and transcript
    let l_bk_root = mac_agy.join(".sync_backups");
    let l_sb_dir = fs::read_dir(&l_bk_root)
        .unwrap()
        .flatten()
        .find(|e| e.file_name().to_string_lossy().starts_with("split_brain_"))
        .expect("Expected split_brain_* backup dir on Local")
        .path()
        .join(cid_pull);
    let (l_bk_count, l_bk_marker) = count_db_steps_and_marker(&l_sb_dir.join(format!("{}.db", cid_pull)));
    assert_eq!(l_bk_count, 20);
    assert_eq!(l_bk_marker, "LOCAL_STALE_20");
    assert!(
        fs::read_to_string(l_sb_dir.join("transcript.jsonl"))
            .unwrap()
            .contains("local_stale_20")
    );

    // Verify PUSH split-brain: Remote DB overwritten with Local's authoritative 60-step DB & remapped
    let r_push_db = remote_agy.join(format!("conversations/{}.db", cid_push));
    let (r_push_count, r_push_marker) = count_db_steps_and_marker(&r_push_db);
    assert_eq!(r_push_count, 60, "Authoritative Local DB must overwrite newer-mtime stale Remote DB");
    assert_eq!(r_push_marker, "LOCAL_WIN_60");
    let r_push_meta = String::from_utf8_lossy(&read_trajectory_metadata_blob(&r_push_db)).to_string();
    assert!(r_push_meta.contains(&remote_uri));
    assert!(!r_push_meta.contains(&mac_uri));

    let r_push_tr = fs::read_to_string(
        remote_agy.join(format!("brain/{}/.system_generated/logs/transcript.jsonl", cid_push)),
    )
    .unwrap();
    assert!(r_push_tr.contains("local_win_60"));

    // Verify Remote split-brain backup preserved the losing 25-step DB and transcript
    let r_bk_root = remote_agy.join(".sync_backups");
    let r_sb_dir = fs::read_dir(&r_bk_root)
        .unwrap()
        .flatten()
        .find(|e| e.file_name().to_string_lossy().starts_with("split_brain_"))
        .expect("Expected split_brain_* backup dir on Remote")
        .path()
        .join(cid_push);
    let (r_bk_count, r_bk_marker) = count_db_steps_and_marker(&r_sb_dir.join(format!("{}.db", cid_push)));
    assert_eq!(r_bk_count, 25);
    assert_eq!(r_bk_marker, "REMOTE_STALE_25");
    assert!(
        fs::read_to_string(r_sb_dir.join("transcript.jsonl"))
            .unwrap()
            .contains("remote_stale_25")
    );
}

#[test]
fn test_global_catalog_instructions_symlinks_and_rules() {
    use agy_sync::catalog::{
        build_catalog_plan, execute_catalog_action, scan_catalog_at_home, CatalogAction,
        CatalogCategory, CatalogDiffStatus,
    };
    use agy_sync::transport::probe_remote;
    use std::collections::BTreeSet;

    let tmp = TempDir::new().unwrap();
    let local_home = tmp.path().join("Users/dev");
    let remote_home = tmp.path().join("home/dev");
    fs::create_dir_all(local_home.join(".gemini/config/rules")).unwrap();
    fs::create_dir_all(remote_home.join(".agents")).unwrap();
    fs::create_dir_all(remote_home.join(".gemini/config/rules")).unwrap();

    // Local has standalone regular `.gemini/GEMINI.md` (older) and a local-only rule
    let local_gemini_md = local_home.join(".gemini/GEMINI.md");
    fs::write(
        &local_gemini_md,
        format!("# Legacy Local Instructions\nHome: {}\n", local_home.display()),
    )
    .unwrap();
    set_file_mtime_secs_ago(&local_gemini_md, 86_400 * 5);
    fs::write(
        local_home.join(".gemini/config/rules/local_diagrams.md"),
        format!("# Local Diagrams\nTools: {}/bin\n", local_home.display()),
    )
    .unwrap();

    // Remote has canonical `.agents/AGENTS.md` (newer) + symlinks `.gemini/AGENTS.md` & `.gemini/GEMINI.md`
    let remote_agents_md = remote_home.join(".agents/AGENTS.md");
    fs::write(
        &remote_agents_md,
        format!("# Unified Global Instructions\nWorkspace: {}/work\n", remote_home.display()),
    )
    .unwrap();
    set_file_mtime_secs_ago(&remote_agents_md, 60);
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&remote_agents_md, remote_home.join(".gemini/AGENTS.md"))
            .unwrap();
        std::os::unix::fs::symlink(&remote_agents_md, remote_home.join(".gemini/GEMINI.md"))
            .unwrap();
    }
    fs::write(
        remote_home.join(".gemini/config/rules/concise_style.md"),
        format!("# Concise Style\nRef: {}/docs\n", remote_home.display()),
    )
    .unwrap();

    let cats = CatalogCategory::parse_filter_list(&[
        "instructions".to_string(),
        "rules".to_string(),
    ])
    .unwrap();
    let l_items = scan_catalog_at_home(&local_home, &cats).unwrap();
    let r_items = scan_catalog_at_home(&remote_home, &cats).unwrap();

    let plan = build_catalog_plan(
        &l_items,
        &r_items,
        &BTreeSet::new(),
        &BTreeSet::new(),
        &BTreeSet::new(),
        false,
    );

    let instr = plan
        .iter()
        .find(|e| e.category == CatalogCategory::Instruction && e.name == "global-instructions")
        .expect("Expected global-instructions entry");
    assert_eq!(instr.status, CatalogDiffStatus::RemoteNewer);
    assert_eq!(instr.suggested_action, CatalogAction::KeepRemotePull);

    let r_rule = plan
        .iter()
        .find(|e| e.category == CatalogCategory::Rule && e.name == "concise_style.md")
        .expect("Expected concise_style.md rule entry");
    assert_eq!(r_rule.status, CatalogDiffStatus::OnlyRemote);
    assert_eq!(r_rule.suggested_action, CatalogAction::KeepRemotePull);

    let l_rule = plan
        .iter()
        .find(|e| e.category == CatalogCategory::Rule && e.name == "local_diagrams.md")
        .expect("Expected local_diagrams.md rule entry");
    assert_eq!(l_rule.status, CatalogDiffStatus::OnlyLocal);
    assert_eq!(l_rule.suggested_action, CatalogAction::KeepLocalPush);

    let ep = RemoteEndpoint::LocalRoot {
        root_home: remote_home.clone(),
    };
    let probe = probe_remote(&ep, &local_home.to_string_lossy(), &local_home).unwrap();

    execute_catalog_action(instr, CatalogAction::KeepRemotePull, &local_home, &probe, false)
        .unwrap();
    execute_catalog_action(r_rule, CatalogAction::KeepRemotePull, &local_home, &probe, false)
        .unwrap();
    execute_catalog_action(l_rule, CatalogAction::KeepLocalPush, &local_home, &probe, false)
        .unwrap();

    // Verify canonical `.agents/AGENTS.md` pulled & remapped on Local
    let pulled_agents = fs::read_to_string(local_home.join(".agents/AGENTS.md")).unwrap();
    assert!(pulled_agents.contains(&local_home.display().to_string()));
    assert!(!pulled_agents.contains(&remote_home.display().to_string()));

    // Verify portable symlinks created on Local pointing to Local's `.agents/AGENTS.md`
    #[cfg(unix)]
    {
        for alias in [".gemini/AGENTS.md", ".gemini/GEMINI.md"] {
            let link_path = local_home.join(alias);
            assert!(
                fs::symlink_metadata(&link_path)
                    .unwrap()
                    .file_type()
                    .is_symlink(),
                "{} must be a symlink",
                alias
            );
            assert_eq!(
                fs::read_link(&link_path).unwrap(),
                local_home.join(".agents/AGENTS.md")
            );
        }
    }

    // Verify old standalone `.gemini/GEMINI.md` was backed up before symlinking
    let bk_parent = local_home.join(".gemini/.sync_backups");
    let instr_bk = fs::read_dir(&bk_parent)
        .unwrap()
        .flatten()
        .find(|e| e.file_name().to_string_lossy().starts_with("instructions_"))
        .expect("Expected instructions_* backup dir for replaced standalone GEMINI.md")
        .path()
        .join("GEMINI.md");
    assert!(
        fs::read_to_string(&instr_bk)
            .unwrap()
            .contains("Legacy Local Instructions")
    );

    // Verify rules remapped on both sides
    let l_concise =
        fs::read_to_string(local_home.join(".gemini/config/rules/concise_style.md")).unwrap();
    assert!(l_concise.contains(&local_home.display().to_string()));
    assert!(!l_concise.contains(&remote_home.display().to_string()));

    let r_diag =
        fs::read_to_string(remote_home.join(".gemini/config/rules/local_diagrams.md")).unwrap();
    assert!(r_diag.contains(&remote_home.display().to_string()));
    assert!(!r_diag.contains(&local_home.display().to_string()));

    // Re-scan must report all three items as Identical
    let l_after = scan_catalog_at_home(&local_home, &cats).unwrap();
    let r_after = scan_catalog_at_home(&remote_home, &cats).unwrap();
    let plan_after = build_catalog_plan(
        &l_after,
        &r_after,
        &BTreeSet::new(),
        &BTreeSet::new(),
        &BTreeSet::new(),
        false,
    );
    assert_eq!(plan_after.len(), 3);
    for entry in &plan_after {
        assert_eq!(
            entry.status,
            CatalogDiffStatus::Identical,
            "Expected {} to be Identical after reconciliation",
            entry.name
        );
    }
}
