use std::{fs, net::TcpListener, process::Command};

#[test]
fn occupied_port_fails_before_opening_the_database() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let dir = std::env::temp_dir().join(format!("r2a-startup-{}", raycast2api::util::new_ulid()));
    fs::create_dir(&dir).unwrap();
    let config = serde_json::json!({
        "host": "127.0.0.1",
        "port": address.port(),
        "api_key": "test-key",
        "raycast_signature_secret": "test-secret",
        "accounts_db": "test.db"
    });
    fs::write(dir.join("config.json"), config.to_string()).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_raycast2api"))
        .current_dir(&dir)
        .env_remove("REDIS_HOST")
        .output()
        .unwrap();
    let db_created = dir.join("test.db").try_exists().unwrap();
    fs::remove_dir_all(dir).unwrap();

    let error = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{error}");
    assert!(
        error.contains(&format!("failed to bind {address}")),
        "{error}"
    );
    assert!(
        !db_created,
        "startup touched SQLite before binding the port"
    );
}
