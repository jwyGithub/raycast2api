//! raycast2api gateway server entry point.
//!
//! The binary does three things: it installs the log formatter, it runs the
//! gateway, and it turns a startup or shutdown failure into an exit code.
//! Everything else — reading the configuration, opening the database,
//! assembling the state, serving — lives in the library, under
//! [`raycast2api::app`], where it can be reached by tests.

#[tokio::main]
async fn main() {
    init_tracing();
    if let Err(message) = raycast2api::app::run().await {
        eprintln!("{message}");
        std::process::exit(1);
    }
}

fn init_tracing() {
    use tracing_subscriber::fmt::time::OffsetTime;
    use tracing_subscriber::{EnvFilter, fmt};
    let timer = OffsetTime::new(
        time::UtcOffset::from_hms(8, 0, 0).expect("valid UTC+8 offset"),
        time::format_description::well_known::Rfc3339,
    );
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,tower_http=info"));
    fmt().with_timer(timer).with_env_filter(filter).init();
}
