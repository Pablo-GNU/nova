use nova_core::storage::Store;

#[test]
fn scheduled_tables_are_created_and_survive_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("core.db");
    let store = Store::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), 7);
    drop(store);
    Store::open(&path).unwrap();
    let conn = rusqlite::Connection::open(path).unwrap();
    for table in ["tasks", "scheduled_tasks", "scheduled_runs"] {
        let count: i64 = conn.query_row("SELECT count(*) FROM sqlite_master WHERE type='table' AND name=?1", [table], |row| row.get(0)).unwrap();
        assert_eq!(count, 1, "missing table {table}");
    }
}
