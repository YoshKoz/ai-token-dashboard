use tempfile::TempDir;

#[test]
fn cursor_reads_plan_from_sqlite() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("state.vscdb");
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    conn.execute_batch(
        "CREATE TABLE ItemTable (key TEXT PRIMARY KEY, value TEXT);",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO ItemTable (key, value) VALUES ('cursorAuth/stripeMembershipType', 'Pro');",
        [],
    )
    .unwrap();
    drop(conn);

    let conn =
        rusqlite::Connection::open_with_flags(&db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    let mut stmt = conn
        .prepare("SELECT value FROM ItemTable WHERE key = 'cursorAuth/stripeMembershipType'")
        .unwrap();
    let plan: String = stmt.query_row([], |r| r.get(0)).unwrap();
    assert_eq!(plan, "Pro");
}

#[test]
fn cursor_returns_none_for_missing_key() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("state.vscdb");
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    conn.execute_batch("CREATE TABLE ItemTable (key TEXT PRIMARY KEY, value TEXT);")
        .unwrap();
    drop(conn);

    let conn =
        rusqlite::Connection::open_with_flags(&db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    let mut stmt = conn
        .prepare("SELECT value FROM ItemTable WHERE key = 'cursorAuth/stripeMembershipType'")
        .unwrap();
    let result = stmt.query_row([], |r| r.get::<_, String>(0));
    assert!(result.is_err());
}
