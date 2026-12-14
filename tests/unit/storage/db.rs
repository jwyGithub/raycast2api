use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn synchronous_store_work_does_not_stall_async_worker() {
    let (send, receive) = tokio::sync::oneshot::channel();
    let other = tokio::spawn(async move {
        send.send(()).unwrap();
    });
    blocking(|| receive.blocking_recv().unwrap());
    other.await.unwrap();
}

#[test]
fn opens_in_memory_and_runs_sql() {
    let db = Db::open(":memory:").unwrap();
    db.lock()
        .batch_execute("CREATE TABLE t (x INTEGER); INSERT INTO t VALUES (1);")
        .unwrap();
    use diesel::sql_types::BigInt;
    #[derive(diesel::QueryableByName)]
    struct Value {
        #[diesel(sql_type = BigInt)]
        x: i64,
    }
    let x = diesel::sql_query("SELECT x FROM t")
        .get_result::<Value>(&mut *db.lock())
        .unwrap()
        .x;
    assert_eq!(x, 1);
}

#[test]
fn creates_missing_parent_directories() {
    let mut path = std::env::temp_dir();
    path.push(format!("r2a-db-mkdir-{}/nested/x.db", std::process::id()));
    let db = Db::open(path.to_str().unwrap()).unwrap();
    db.lock()
        .batch_execute("CREATE TABLE t (x INTEGER)")
        .unwrap();
    assert!(path.exists());
    let _ = std::fs::remove_dir_all(path.parent().unwrap().parent().unwrap());
}

#[test]
fn parent_that_is_a_file_is_an_error() {
    // 父路径是一个普通文件时,建目录失败,报错而非 panic。
    let mut file = std::env::temp_dir();
    file.push(format!("r2a-db-file-{}", std::process::id()));
    std::fs::write(&file, "x").unwrap();
    let db_path = format!("{}/x.db", file.to_str().unwrap());
    assert!(Db::open(&db_path).is_err());
    let _ = std::fs::remove_file(&file);
}
