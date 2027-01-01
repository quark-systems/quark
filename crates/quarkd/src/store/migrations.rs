//! Schema migrations, one SQL file each under `migrations/`.
//!
//! A migration's version is its position in [`MIGRATIONS`] (first is 1), and
//! its file is named `NNNN_name.sql` with that version. Add a migration by
//! adding a file and one line at the end of the list. If another branch took
//! the same number first, renumber yours at rebase: rename the file and its
//! line. Never edit a migration that has shipped.
//!
//! # Older quarkds on a newer database
//!
//! After an update rolls back, an older quarkd can meet a database a newer one
//! migrated. A migration marked `additive` only adds what older code ignores
//! (a table, a column with a default, an index), so an older quarkd may keep
//! using a database that has it. [`MIN_READER`] is the schema version of the
//! last migration that isn't additive, and is stored in the `schema_compat`
//! table: a quarkd whose [`SCHEMA_VERSION`] is at least that opens the newer
//! database as it is, without migrating it down. Anything else that renames,
//! drops or changes the meaning of data is not additive.

use rusqlite::Connection;

use super::{Result, StoreError};

pub(super) struct Migration {
    pub name: &'static str,
    pub sql: &'static str,
    /// Older code keeps working with it applied (see the module docs).
    pub additive: bool,
}

macro_rules! migration {
    ($name:literal) => {
        Migration {
            name: $name,
            sql: include_str!(concat!("migrations/", $name, ".sql")),
            additive: false,
        }
    };
    ($name:literal, additive) => {
        Migration {
            name: $name,
            sql: include_str!(concat!("migrations/", $name, ".sql")),
            additive: true,
        }
    };
}

pub(super) const MIGRATIONS: &[Migration] = &[
    migration!("0001_initial"),
    migration!("0002_adapter_call_detail"),
    migration!("0003_project_creation"),
    migration!("0004_event_subjects"),
    migration!("0005_transcript_index"),
    migration!("0006_task_activity"),
    migration!("0007_pr_center"),
    migration!("0008_gate_evidence"),
    migration!("0009_repeat_decisions"),
    migration!("0010_memory_proposals"),
    migration!("0011_accounts"),
    migration!("0012_dispatch_records"),
    migration!("0013_task_failovers"),
    migration!("0014_task_agent"),
    migration!("0015_decision_log"),
    migration!("0016_issue_drafts"),
    migration!("0017_decision_beads"),
    migration!("0018_pr_conversation"),
    migration!("0019_project_archive"),
    migration!("0020_account_keys"),
    migration!("0021_task_cleared"),
    migration!("0022_coordinator_compaction"),
    migration!("0023_compaction_percent"),
    migration!("0024_coordinator_switches"),
    migration!("0025_task_worktree_at"),
    migration!("0026_default_account_keys"),
    migration!("0027_coordinator_outbox", additive),
    migration!("0028_account_states", additive),
    migration!("0029_project_hidden", additive),
    migration!("0030_collections", additive),
    migration!("0031_preferences", additive),
    migration!("0032_collection_collapsed", additive),
    migration!("0033_project_icon", additive),
    migration!("0034_coordinator_pull_requests", additive),
    migration!("0035_pull_request_landing", additive),
    migration!("0036_worker_questions_with_coordinator", additive),
    migration!("0037_task_host", additive),
    migration!("0038_credentials", additive),
    migration!("0039_memory_proposal_issue", additive),
    migration!("0040_task_issues", additive),
    migration!("0041_memory_changes", additive),
    migration!("0042_task_pull_requests", additive),
    migration!("0043_merge_targets", additive),
    migration!("0044_artifacts", additive),
    migration!("0045_artifact_comments", additive),
    migration!("0046_merge_any_branch", additive),
    migration!("0047_task_parked", additive),
    migration!("0048_side_chats", additive),
    migration!("0049_comment_threads", additive),
    migration!("0050_project_owners", additive),
    migration!("0051_issue_tracking", additive),
    migration!("0052_decision_records", additive),
    migration!("0053_account_owners", additive),
    migration!("0054_project_cloud_accounts", additive),
    migration!("0055_telemetry_level", additive),
    migration!("0056_project_cloud_region", additive),
    migration!("0057_project_links", additive),
    migration!("0058_project_moves", additive),
    migration!("0059_project_parents", additive),
    migration!("0060_project_link_gates", additive),
    migration!("0061_project_move_targets", additive),
    migration!("0062_project_secrets", additive),
    migration!("0063_project_move_groups", additive),
    migration!("0064_project_splits", additive),
    migration!("0065_project_split_applied", additive),
    migration!("0066_project_transfers", additive),
    migration!("0067_removed_pull_requests", additive),
    migration!("0068_memory_book", additive),
    migration!("0069_memory_curator", additive),
    migration!("0070_review_rounds", additive),
    migration!("0071_memory_curation_read", additive),
    migration!("0072_round_ready_owed", additive),
    migration!("0073_round_reviews", additive),
    migration!("0074_accepted_rounds", additive),
    migration!("0075_round_verifications", additive),
    migration!("0076_verification_driver_asks", additive),
    migration!("0077_request_answers", additive),
    migration!("0078_transcript_unreadable", additive),
    migration!("0079_project_secret_last_used", additive),
    migration!("0080_pull_request_leftovers", additive),
    migration!("0081_task_warning", additive),
    migration!("0082_merge_tells", additive),
    migration!("0083_task_warnings", additive),
    migration!("0084_host_unasked_tells", additive),
    migration!("0085_devices", additive),
    migration!("0086_pr_rebases", additive),
    migration!("0087_paired_devices", additive),
    migration!("0088_devices_paired", additive),
    migration!("0089_pr_merge_waits", additive),
    migration!("0090_leftovers_unknown_tells", additive),
    migration!("0091_merge_cooldown", additive),
    migration!("0092_secret_audit", additive),
    migration!("0093_audit_log", additive),
    migration!("0094_owner_issuers", additive),
    migration!("0095_audit_signin", additive),
    migration!("0096_audit_log_retention", additive),
    migration!("0097_attribution", additive),
    migration!("0098_pr_approved_heads", additive),
    migration!("0099_agent_generations", additive),
    migration!("0100_task_process_only", additive),
    migration!("0101_memory_curation_edits", additive),
    migration!("0102_merge_requests", additive),
];

/// The schema version a fully migrated database has.
pub(super) const SCHEMA_VERSION: i64 = MIGRATIONS.len() as i64;

/// The oldest schema a quarkd must know to use a database at
/// [`SCHEMA_VERSION`]: the version after the last migration that isn't
/// additive. Migrations up to 0026 shipped before this existed and count as
/// not additive.
pub(super) const MIN_READER: i64 = {
    let mut v = MIGRATIONS.len();
    while v > 0 && MIGRATIONS[v - 1].additive {
        v -= 1;
    }
    v as i64
};

/// The `min_reader` a newer quarkd recorded, if any.
fn recorded_min_reader(conn: &Connection) -> Result<Option<i64>> {
    let has_table: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'schema_compat')",
        [],
        |r| r.get(0),
    )?;
    if !has_table {
        return Ok(None);
    }
    Ok(conn
        .query_row("SELECT min_reader FROM schema_compat", [], |r| r.get(0))
        .ok())
}

/// The schema version of the database behind `conn`, or an error when a
/// newer quarkd migrated it past what this one can use (see the module docs).
/// It changes nothing, so a reader that never migrates can ask it too.
pub(super) fn usable_version(conn: &Connection) -> Result<i64> {
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version > SCHEMA_VERSION && !recorded_min_reader(conn)?.is_some_and(|m| m <= SCHEMA_VERSION)
    {
        return Err(StoreError::Invalid(format!(
            "database schema {version} is newer than this quarkd ({SCHEMA_VERSION})"
        )));
    }
    Ok(version)
}

/// Bring `conn` up to [`SCHEMA_VERSION`], one transaction per migration.
pub(super) fn migrate(conn: &mut Connection) -> Result<()> {
    let version = usable_version(conn)?;
    if version > SCHEMA_VERSION {
        tracing::info!(
            schema = version,
            ours = SCHEMA_VERSION,
            "database is from a newer quarkd, with only additive changes since ours; using it as it is"
        );
        return Ok(());
    }
    for (i, m) in MIGRATIONS.iter().enumerate().skip(version as usize) {
        let tx = conn.transaction()?;
        tx.execute_batch(m.sql)?;
        tx.pragma_update(None, "user_version", i as i64 + 1)?;
        tx.commit()?;
        tracing::info!(migration = m.name, "applied schema migration");
    }
    // Said again on every open, so it stays right after this quarkd migrates.
    conn.execute_batch(&format!(
        "CREATE TABLE IF NOT EXISTS schema_compat (min_reader INTEGER NOT NULL);
         DELETE FROM schema_compat;
         INSERT INTO schema_compat (min_reader) VALUES ({MIN_READER});"
    ))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn min_reader_follows_the_last_non_additive_migration() {
        const {
            assert!(MIN_READER <= SCHEMA_VERSION);
            // Migrations through 0026 shipped before `additive` existed.
            assert!(MIN_READER >= 26);
        };
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn).unwrap();
        assert_eq!(recorded_min_reader(&conn).unwrap(), Some(MIN_READER));
    }

    #[test]
    fn opens_a_newer_database_only_when_its_changes_are_additive() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn).unwrap();
        // A newer quarkd added an additive migration.
        conn.pragma_update(None, "user_version", SCHEMA_VERSION + 1)
            .unwrap();
        conn.execute("CREATE TABLE later (x INTEGER)", []).unwrap();
        migrate(&mut conn).unwrap();
        let v: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v, SCHEMA_VERSION + 1, "not migrated down");
        // One whose newer migration wasn't additive.
        conn.execute(
            "UPDATE schema_compat SET min_reader = ?1",
            [SCHEMA_VERSION + 1],
        )
        .unwrap();
        assert!(migrate(&mut conn).is_err());
        // One from before schema_compat.
        conn.execute("DROP TABLE schema_compat", []).unwrap();
        assert!(migrate(&mut conn).is_err());
    }

    #[test]
    fn a_reader_is_told_whether_it_can_use_the_database() {
        let mut conn = Connection::open_in_memory().unwrap();
        // One an older quarkd made: usable, and this quarkd would migrate it.
        assert_eq!(usable_version(&conn).unwrap(), 0);
        migrate(&mut conn).unwrap();
        assert_eq!(usable_version(&conn).unwrap(), SCHEMA_VERSION);
        // A newer quarkd's additive migration: usable as it is.
        conn.pragma_update(None, "user_version", SCHEMA_VERSION + 1)
            .unwrap();
        assert_eq!(usable_version(&conn).unwrap(), SCHEMA_VERSION + 1);
        // One that isn't additive: refused, and nothing is written.
        conn.execute(
            "UPDATE schema_compat SET min_reader = ?1",
            [SCHEMA_VERSION + 1],
        )
        .unwrap();
        assert!(usable_version(&conn).is_err());
        assert_eq!(
            recorded_min_reader(&conn).unwrap(),
            Some(SCHEMA_VERSION + 1)
        );
    }

    #[test]
    fn task_warnings_migration_carries_the_old_warning_and_keeps_its_columns() {
        // The schema before this branch's migration: 0082, the last one
        // before `warnings` (0083).
        const BEFORE: usize = 82;
        let mut conn = Connection::open_in_memory().unwrap();
        for (i, m) in MIGRATIONS.iter().take(BEFORE).enumerate() {
            let tx = conn.transaction().unwrap();
            tx.execute_batch(m.sql).unwrap();
            tx.pragma_update(None, "user_version", (i + 1) as i64)
                .unwrap();
            tx.commit().unwrap();
        }
        conn.execute(
            "INSERT INTO projects (id, name, created_at, updated_at) VALUES ('p', 'P', 't', 't')",
            [],
        )
        .unwrap();
        let insert = |id: &str, warning: &str, kind: Option<&str>| {
            conn.execute(
                "INSERT INTO tasks (id, project_id, engine_id, title, state, created_at, updated_at, warning, warning_kind)
                 VALUES (?1, 'p', ?1, 'T', 'running', 't', 't', ?2, ?3)",
                rusqlite::params![id, warning, kind],
            )
            .unwrap()
        };
        insert("retry", "Trying again: busy (try 2 of 5)", Some("retry"));
        insert("unkind", "may pause", None);
        migrate(&mut conn).unwrap();
        assert_eq!(usable_version(&conn).unwrap(), SCHEMA_VERSION);

        let warnings = |id: &str| -> serde_json::Value {
            let raw: String = conn
                .query_row("SELECT warnings FROM tasks WHERE id = ?1", [id], |r| {
                    r.get(0)
                })
                .unwrap();
            serde_json::from_str(&raw).unwrap()
        };
        assert_eq!(
            warnings("retry"),
            serde_json::json!([{"reason": "Trying again: busy (try 2 of 5)", "kind": "retry"}])
        );
        // A warning stored without a kind reads as a launch warning.
        assert_eq!(
            warnings("unkind"),
            serde_json::json!([{"reason": "may pause", "kind": "launch"}])
        );
        // The old columns still exist and can be selected, now empty: an
        // older quarkd on this database shows no stale warning.
        let (warning, kind): (Option<String>, Option<String>) = conn
            .query_row(
                "SELECT warning, warning_kind FROM tasks WHERE id = 'retry'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((warning, kind), (None, None));
    }

    #[test]
    fn pr_rebases_migration_upgrades_from_85_and_keeps_the_chain() {
        // The schema before this migration: 0085, the last one before
        // `pr_rebases` (0086).
        const BEFORE: usize = 85;
        let mut conn = Connection::open_in_memory().unwrap();
        for (i, m) in MIGRATIONS.iter().take(BEFORE).enumerate() {
            let tx = conn.transaction().unwrap();
            tx.execute_batch(m.sql).unwrap();
            tx.pragma_update(None, "user_version", (i + 1) as i64)
                .unwrap();
            tx.commit().unwrap();
        }
        migrate(&mut conn).unwrap();
        assert_eq!(usable_version(&conn).unwrap(), SCHEMA_VERSION);
        conn.execute(
            "INSERT INTO pr_rebases (pull_request_url, from_sha, to_sha, recorded_at)
             VALUES ('https://github.com/o/r/pull/1', 'a', 'b', 't'),
                    ('https://github.com/o/r/pull/1', 'b', 'c', 't')",
            [],
        )
        .unwrap();
        let rows: Vec<(String, String)> = conn
            .prepare("SELECT from_sha, to_sha FROM pr_rebases ORDER BY rowid")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(
            rows,
            vec![("a".into(), "b".into()), ("b".into(), "c".into())]
        );
    }

    #[test]
    fn pr_merge_waits_migration_upgrades_from_88() {
        const BEFORE: usize = 88;
        let mut conn = Connection::open_in_memory().unwrap();
        for (i, m) in MIGRATIONS.iter().take(BEFORE).enumerate() {
            let tx = conn.transaction().unwrap();
            tx.execute_batch(m.sql).unwrap();
            tx.pragma_update(None, "user_version", (i + 1) as i64)
                .unwrap();
            tx.commit().unwrap();
        }
        migrate(&mut conn).unwrap();
        assert_eq!(usable_version(&conn).unwrap(), SCHEMA_VERSION);
        conn.execute(
            "INSERT INTO pr_merge_waits (pull_request_id, head_sha, kind, text, since, until)
             VALUES ('pr1', 'h1', 'rate_limited', 'waiting', 't', 'u')",
            [],
        )
        .unwrap();
        let kind: String = conn
            .query_row(
                "SELECT kind FROM pr_merge_waits WHERE pull_request_id = 'pr1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(kind, "rate_limited");
        conn.execute(
            "INSERT INTO pr_merge_wait_reports (pull_request_id, head_sha, reported_at)
             VALUES ('pr1', 'h1', 't')",
            [],
        )
        .unwrap();
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM pr_merge_wait_reports", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(n, 1);
    }

    #[test]
    fn leftovers_unknown_tells_migration_upgrades_from_89() {
        const BEFORE: usize = 89;
        let mut conn = Connection::open_in_memory().unwrap();
        for (i, m) in MIGRATIONS.iter().take(BEFORE).enumerate() {
            let tx = conn.transaction().unwrap();
            tx.execute_batch(m.sql).unwrap();
            tx.pragma_update(None, "user_version", (i + 1) as i64)
                .unwrap();
            tx.commit().unwrap();
        }
        migrate(&mut conn).unwrap();
        assert_eq!(usable_version(&conn).unwrap(), SCHEMA_VERSION);
        conn.execute(
            "INSERT INTO leftovers_unknown_tells (pull_request_id, told_at)
             VALUES ('pr1', 't')",
            [],
        )
        .unwrap();
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM leftovers_unknown_tells", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(n, 1);
    }

    #[test]
    fn owner_issuers_migration_upgrades_from_93_and_keeps_existing_runners() {
        const BEFORE: usize = 93;
        let mut conn = Connection::open_in_memory().unwrap();
        for (i, m) in MIGRATIONS.iter().take(BEFORE).enumerate() {
            let tx = conn.transaction().unwrap();
            tx.execute_batch(m.sql).unwrap();
            tx.pragma_update(None, "user_version", (i + 1) as i64)
                .unwrap();
            tx.commit().unwrap();
        }
        conn.execute(
            "INSERT INTO projects (id, name, created_at, updated_at) VALUES ('p', 'P', 't', 't')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO project_owners (project_id, user_id, name, email, github, updated_at)
             VALUES ('p', 'usr_1', 'Ada', '42+ada@users.noreply.github.com', 'ada', 't')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO account_owners (account_id, user_id, name) VALUES ('a1', 'usr_1', 'Ada')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO audit_log (format_version, id, ts, action, result, target_kind, target_id, \
             actor_kind, accountable_source) VALUES (1, 'entry_1', 't', 'secret.create', 'done', \
             'project_secret', 'sec_1', 'person', 'not_known')",
            [],
        )
        .unwrap();
        migrate(&mut conn).unwrap();
        // Rows already in audit_log survive, with the new columns null.
        let kept: (String, Option<String>, Option<String>) = conn
            .query_row(
                "SELECT action, before_subject, after_subject FROM audit_log WHERE id = 'entry_1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(kept, ("secret.create".to_string(), None, None));
        let (issuer, proof, runs_work, vouched): (String, String, i64, String) = conn
            .query_row(
                "SELECT issuer, proof, runs_work, issuer_subject FROM project_owners WHERE project_id = 'p'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(issuer, "", "issuer stays empty until start fills it");
        assert_eq!(
            proof, "quark_cloud",
            "existing owners are Quark Cloud owners"
        );
        assert_eq!(runs_work, 1, "existing owners ran their work");
        assert_eq!(vouched, "usr_1", "migration vouches for the existing owner");
        let (issuer, vouched): (String, String) = conn
            .query_row(
                "SELECT issuer, issuer_subject FROM account_owners WHERE account_id = 'a1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(issuer, "");
        assert_eq!(vouched, "usr_1");
    }

    #[test]
    fn file_numbers_match_positions() {
        for (i, m) in MIGRATIONS.iter().enumerate() {
            let prefix = format!("{:04}_", i + 1);
            assert!(
                m.name.starts_with(&prefix),
                "migration {} is at position {}; rename it {prefix}...",
                m.name,
                i + 1
            );
        }
    }

    #[test]
    fn every_file_is_listed() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/store/migrations");
        let mut files: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|f| f.ends_with(".sql"))
            .collect();
        files.sort();
        let listed: Vec<String> = MIGRATIONS
            .iter()
            .map(|m| format!("{}.sql", m.name))
            .collect();
        assert_eq!(files, listed);
    }
}
