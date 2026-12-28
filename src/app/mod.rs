//! 应用启动、服务运行与退出收尾。

mod bootstrap;
mod constants;
mod jobs;
mod serve;
mod state;

pub(super) async fn run() -> Result<(), String> {
    bootstrap::init_tracing();
    let settings = bootstrap::load_settings()?;
    // 端口冲突时必须在打开数据库、恢复未完成统计之前退出。
    let listener = serve::bind(&settings).await?;
    let (state, client) = state::build(settings).await?;
    bootstrap::recover(&state)?;

    let mut jobs = jobs::start(&state, client);
    let request_log = state.log.clone();
    let outcome = serve::run(listener, state).await;
    jobs.shutdown().await;
    if let Err(error) = request_log.flush() {
        raycast2api::trace_warn!("log-store", "{}", error);
    }
    outcome
}
