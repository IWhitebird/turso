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
                            conn.execute(&format!("INSERT INTO w VALUES ({id})"))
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
