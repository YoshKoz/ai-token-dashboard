use tempfile::TempDir;

/// Codex uses SQLite at ~/.codex/state_5.sqlite with a threads table.
#[test]
fn parses_codex_thread_tokens_from_sqlite() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("state_5.sqlite");
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    conn.execute_batch(
        "CREATE TABLE threads (tokens_used INTEGER, created_at_ms INTEGER, created_at INTEGER);",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO threads (tokens_used, created_at_ms) VALUES (150, ?1)",
        rusqlite::params![chrono::Utc::now().timestamp_millis()],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO threads (tokens_used, created_at_ms) VALUES (50, ?1)",
        rusqlite::params![chrono::Utc::now().timestamp_millis()],
    )
    .unwrap();
    // Old row skipped
    conn.execute(
        "INSERT INTO threads (tokens_used, created_at_ms) VALUES (9999, 0)",
        [],
    )
    .unwrap();
    drop(conn);

    let now = chrono::Utc::now();
    let month_start_ms = now
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .map(|d| d.and_utc().timestamp_millis())
        .unwrap();

    let conn = rusqlite::Connection::open_with_flags(
        &db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let mut stmt = conn
        .prepare(
            "SELECT tokens_used, COALESCE(created_at_ms, created_at * 1000) AS ts \
             FROM threads WHERE COALESCE(created_at_ms, created_at * 1000) >= ?1 AND tokens_used > 0",
        )
        .unwrap();
    let total: u64 = stmt
        .query_map([month_start_ms], |r| Ok(r.get::<_, i64>(0)? as u64))
        .unwrap()
        .filter_map(|r| r.ok())
        .map(|t| t)
        .sum();

    assert_eq!(total, 200);
}

#[test]
fn codex_parses_status_output() {
    let text = "5h limit:   [████████████████████] 99% left (resets 21:12)
                 Weekly limit: [█████████████████░░░] 84% left (resets 09:12 on 7 Jun)";
    let re_5h = regex::Regex::new(r"5h limit.*?(\d+)% left.*?resets (\d{1,2}:\d{2})\)").unwrap();
    let re_weekly =
        regex::Regex::new(r"Weekly limit.*?(\d+)% left.*?resets (\d{1,2}:\d{2}) on (\d{1,2} \w+)")
            .unwrap();

    let cap = re_5h.captures(text).unwrap();
    let pct_left_5h: f64 = cap.get(1).unwrap().as_str().parse().unwrap();
    assert!((pct_left_5h - 99.0).abs() < 0.01);

    let cap = re_weekly.captures(text).unwrap();
    let pct_left_w: f64 = cap.get(1).unwrap().as_str().parse().unwrap();
    assert!((pct_left_w - 84.0).abs() < 0.01);
}

#[test]
fn codex_parses_account_plan() {
    let re = regex::Regex::new(r"Account:.*\(([^)]+)\)").unwrap();
    let text = "Account: user@example.com (Plus)";
    let plan = re
        .captures(text)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string());
    assert_eq!(plan, Some("Plus".into()));
}
