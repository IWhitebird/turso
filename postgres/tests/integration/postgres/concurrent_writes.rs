use crate::common::TempDatabase;
use std::sync::{Arc, Barrier};
use turso_core::{Numeric, StepResult, Value};

/// Statements of several sessions that write at the same time wait for each
/// other's write lock, as PostgreSQL's wait for a row lock does, instead of
/// failing with 55P03 (`Database is busy`).
#[test]
fn concurrent_inserts_of_several_sessions_wait_for_the_write_lock() {
    const SESSIONS: usize = 8;
    const ROWS: usize = 50;
    let tmp_db = TempDatabase::builder().build();
    tmp_db
        .connect_postgres()
        .execute("CREATE TABLE w (id int PRIMARY KEY)")
        .unwrap();
    let start = Arc::new(Barrier::new(SESSIONS));
    let failures: Vec<String> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..SESSIONS)
            .map(|session| {
                let conn = tmp_db.connect_postgres();
                let start = Arc::clone(&start);
                scope.spawn(move || {
                    start.wait();
                    (0..ROWS)
                        .filter_map(|row| {
                            let id = session * ROWS + row;
                            conn.execute(format!("INSERT INTO w VALUES ({id})"))
                                .err()
                                .map(|error| format!("insert {id}: {error}"))
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|worker| worker.join().unwrap())
            .collect()
    });
    assert_eq!(failures, Vec::<String>::new());

    let conn = tmp_db.connect_postgres();
    let mut rows = conn.query("SELECT count(*) FROM w").unwrap().unwrap();
    let StepResult::Row = rows.step().unwrap() else {
        panic!("count(*) returned no row");
    };
    assert_eq!(
        rows.row().unwrap().get_value(0),
        &Value::Numeric(Numeric::Integer((SESSIONS * ROWS) as i64))
    );
}

/// A statement outside BEGIN ... COMMIT that is still running does not make
/// the COMMIT of another session's transaction fail. It did when it held the
/// exclusive write lock: the transaction failed with a write-write conflict,
/// although the two wrote different tables.
#[test]
fn a_running_single_statement_does_not_fail_the_commit_of_another_session() {
    let tmp_db = TempDatabase::builder().build();
    let setup = tmp_db.connect_postgres();
    setup
        .execute("CREATE TABLE a (id int PRIMARY KEY)")
        .unwrap();
    setup
        .execute("CREATE TABLE b (id int PRIMARY KEY, note text)")
        .unwrap();
    setup.execute("INSERT INTO b VALUES (1, 'old')").unwrap();

    let in_transaction = tmp_db.connect_postgres();
    in_transaction.execute("BEGIN").unwrap();
    in_transaction.execute("INSERT INTO a VALUES (1)").unwrap();

    let single_statement = tmp_db.connect_postgres();
    let mut update = single_statement
        .query("UPDATE b SET note = 'new' WHERE id = 1 RETURNING note")
        .unwrap()
        .unwrap();
    let StepResult::Row = update.step().unwrap() else {
        panic!("UPDATE ... RETURNING returned no row");
    };

    in_transaction.execute("COMMIT").unwrap();

    while !matches!(update.step().unwrap(), StepResult::Done) {}
    drop(update);
    let mut rows = setup
        .query("SELECT (SELECT count(*) FROM a), (SELECT note FROM b)")
        .unwrap()
        .unwrap();
    let StepResult::Row = rows.step().unwrap() else {
        panic!("the check query returned no row");
    };
    let row = rows.row().unwrap();
    assert_eq!(row.get_value(0), &Value::Numeric(Numeric::Integer(1)));
    assert_eq!(row.get_value(1), &Value::build_text("new"));
}

/// Two single statements that update the same row at the same time both take
/// effect, as in PostgreSQL, where the second waits for the first.
#[test]
fn single_statements_that_update_one_row_at_the_same_time_all_take_effect() {
    const SESSIONS: usize = 8;
    const UPDATES: usize = 40;
    let tmp_db = TempDatabase::builder().build();
    let setup = tmp_db.connect_postgres();
    setup
        .execute("CREATE TABLE counter (id int PRIMARY KEY, n int NOT NULL)")
        .unwrap();
    setup.execute("INSERT INTO counter VALUES (1, 0)").unwrap();
    let start = Arc::new(Barrier::new(SESSIONS));
    let failures: Vec<String> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..SESSIONS)
            .map(|_| {
                let conn = tmp_db.connect_postgres();
                let start = Arc::clone(&start);
                scope.spawn(move || {
                    start.wait();
                    (0..UPDATES)
                        .filter_map(|_| {
                            conn.execute("UPDATE counter SET n = n + 1 WHERE id = 1")
                                .err()
                                .map(|error| error.to_string())
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|worker| worker.join().unwrap())
            .collect()
    });
    assert_eq!(failures, Vec::<String>::new());

    let mut rows = setup.query("SELECT n FROM counter").unwrap().unwrap();
    let StepResult::Row = rows.step().unwrap() else {
        panic!("the counter has no row");
    };
    assert_eq!(
        rows.row().unwrap().get_value(0),
        &Value::Numeric(Numeric::Integer((SESSIONS * UPDATES) as i64))
    );
}
