use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

pub(crate) struct RedisServer(Child, PathBuf);

impl Drop for RedisServer {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
        let _ = std::fs::remove_file(&self.1);
    }
}

pub(crate) async fn start_redis() -> (RedisServer, redis::aio::ConnectionManager) {
    let socket = std::env::temp_dir().join(format!("r2a-cache-{}.sock", crate::util::new_uuid()));
    let server = RedisServer(
        Command::new("redis-server")
            .args([
                "--port",
                "0",
                "--save",
                "",
                "--appendonly",
                "no",
                "--unixsocketperm",
                "700",
                "--unixsocket",
            ])
            .arg(&socket)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
        socket.clone(),
    );
    let client = redis::Client::open(format!("redis+unix://{}?db=1", socket.display())).unwrap();
    let connection = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match client.get_connection_manager().await {
                Ok(connection) => break connection,
                Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
            }
        }
    })
    .await
    .unwrap();
    (server, connection)
}
