use crate::common::TempDatabase;
use turso_core::{Numeric, StepResult, Value};

/// A partial index whose WHERE names its table, as Drizzle writes
/// `WHERE "entries"."type" = 'email'`, follows the table when it is
/// renamed. Else the stored index names a table that no longer exists, and the
/// database cannot be opened again.
#[test]
fn renamed_table_keeps_a_partial_index_that_names_it() {
    let db = TempDatabase::builder().build();
    let conn = db.connect_postgres();
    conn.execute(
        "CREATE TABLE entries (id int PRIMARY KEY, type text, value text);
         CREATE UNIQUE INDEX entries_type_value_unique ON entries USING btree (type, value)
             WHERE \"entries\".\"type\" = 'email';
         ALTER TABLE entries RENAME TO email_entries;
         INSERT INTO email_entries VALUES (1, 'email', 'a@example.com');",
    )
    .unwrap();
    conn.close().unwrap();
    drop(conn);

    let db = db.reopen();
    let conn = db.connect_postgres();
    let error = conn
        .execute("INSERT INTO email_entries VALUES (2, 'email', 'a@example.com')")
        .unwrap_err();
    assert_eq!(error.sqlstate, "23505", "{}", error.message);
    conn.execute("INSERT INTO email_entries VALUES (3, 'phone', 'a@example.com')")
        .unwrap();
    let mut rows = conn
        .query("SELECT count(*) FROM email_entries")
        .unwrap()
        .unwrap();
    let StepResult::Row = rows.step().unwrap() else {
        panic!("count(*) returned no row");
    };
    assert_eq!(
        rows.row().unwrap().get_value(0),
        &Value::Numeric(Numeric::Integer(2))
    );
}
