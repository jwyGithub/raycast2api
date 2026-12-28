//! raycast2api gateway server entry point.

mod app;

#[tokio::main]
async fn main() {
    if let Err(message) = app::run().await {
        eprintln!("{message}");
        std::process::exit(1);
    }
}
