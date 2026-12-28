//! 一次性启动初始化与恢复。

use super::constants::CONFIG_FILE_NAME;

use std::sync::Arc;

use raycast2api::config::Settings;
use raycast2api::server::state::SharedState;

pub(super) fn init_tracing() {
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

pub(super) fn load_settings() -> Result<Arc<Settings>, String> {
    Settings::from_path(std::path::Path::new(CONFIG_FILE_NAME))
        .map(Arc::new)
        .map_err(|err| {
            format!(
                "configuration error: {err}\nCreate a {CONFIG_FILE_NAME} file with api_key and raycast_signature_secret (see config.example.json)."
            )
        })
}

pub(super) fn recover(state: &SharedState) -> Result<(), String> {
    state
        .statistics
        .interrupt_unfinished()
        .map_err(|error| format!("failed to recover unfinished statistics: {error}"))?;
    Ok(())
}
