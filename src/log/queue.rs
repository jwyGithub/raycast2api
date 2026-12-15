//! 单写线程按提交顺序处理入站、重试和响应，容量包含正在写的任务。
use crate::storage::db::{Db, blocking};
use diesel::SqliteConnection;
use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};

const MAX_WRITES: u64 = 256;
const MAX_BYTES: usize = 32 * 1024 * 1024;

const BATCH_WRITES: usize = 16;
// 大正文有自己的事务，不能放进批量事务。
const BATCH_BYTES: usize = super::store::INLINE_LIMIT;

type Write = Box<dyn FnOnce(&mut SqliteConnection) -> bool + Send>;

fn persist(db: &Db, batch: &mut Vec<Write>) -> u64 {
    let size = batch.len() as u64;
    let mut conn = db.lock();
    if size == 1 {
        return u64::from(!batch.pop().unwrap()(&mut conn));
    }
    let result = conn.immediate_transaction(|conn| {
        let mut failed = 0;
        for write in batch.drain(..) {
            failed += u64::from(!write(conn));
        }
        Ok::<_, diesel::result::Error>(failed)
    });
    result.unwrap_or_else(|error| {
        crate::trace_error!("log-store", "batch of {} writes failed: {}", size, error);
        size
    })
}

#[derive(Default)]
struct Pending {
    writes: VecDeque<(usize, Write)>,
    bytes: usize,
    issued: u64,
    submitted: u64,
    completed: u64,
    failed: u64,
    closed: bool,
}

impl Pending {
    fn must_wait(&self, ticket: u64, bytes: usize) -> bool {
        ticket != self.submitted
            || self.submitted - self.completed >= MAX_WRITES
            || (self.submitted != self.completed && self.bytes + bytes > MAX_BYTES)
    }
}

#[derive(Default)]
struct Shared {
    pending: Mutex<Pending>,
    ready: Condvar,
    progress: Condvar,
}

pub(super) struct WriteQueue {
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
}

impl WriteQueue {
    pub fn new(db: Db) -> Self {
        let shared = Arc::new(Shared::default());
        let queue = shared.clone();
        let worker = thread::Builder::new()
            .name("request-log".into())
            .spawn(move || {
                let mut batch = Vec::with_capacity(BATCH_WRITES);
                let mut pending = queue.pending.lock().unwrap();
                loop {
                    pending = queue
                        .ready
                        .wait_while(pending, |p| p.writes.is_empty() && !p.closed)
                        .unwrap();
                    if pending.writes.is_empty() {
                        break;
                    }
                    // 只合并已经到达的写入，限制单次持有共享写锁的工作量。
                    let mut bytes = 0;
                    while batch.len() < BATCH_WRITES
                        && let Some((next, _)) = pending.writes.front()
                    {
                        if !batch.is_empty() && bytes + next > BATCH_BYTES {
                            break;
                        }
                        let (cost, job) = pending.writes.pop_front().unwrap();
                        bytes += cost;
                        batch.push(job);
                    }
                    drop(pending);
                    let count = batch.len() as u64;
                    let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        persist(&db, &mut batch)
                    }))
                    .unwrap_or_else(|_| {
                        crate::trace_error!(
                            "log-store",
                            "request log batch panicked, {} writes affected",
                            count
                        );
                        count
                    });
                    batch.clear();
                    pending = queue.pending.lock().unwrap();
                    pending.completed += count;
                    pending.bytes -= bytes;
                    pending.failed += failed;
                    queue.progress.notify_all();
                }
            })
            .expect("start request log writer");
        Self {
            shared,
            worker: Some(worker),
        }
    }

    pub fn submit(
        &self,
        id: &str,
        part: &'static str,
        bytes: usize,
        write: impl FnOnce(&mut SqliteConnection, &str) -> diesel::QueryResult<usize> + Send + 'static,
    ) {
        let bytes = bytes + id.len();
        let mut pending = self.shared.pending.lock().unwrap();
        // 排队者按取号顺序获得容量，避免大日志长期被小日志插队。
        let ticket = pending.issued;
        pending.issued += 1;
        if pending.must_wait(ticket, bytes) {
            crate::trace_debug!(
                "log-store",
                "backpressure pending={} bytes={} incoming={}",
                pending.submitted - pending.completed,
                pending.bytes,
                bytes
            );
            pending = blocking(|| {
                self.shared
                    .progress
                    .wait_while(pending, |p| p.must_wait(ticket, bytes))
                    .unwrap()
            });
        }
        let id = id.to_owned();
        let job: Write = Box::new(move |conn| match write(conn, &id) {
            Ok(_) => true,
            Err(e) => {
                crate::trace_warn!("log-store", "request log {} ({}): {}", part, id, e);
                false
            }
        });
        pending.writes.push_back((bytes, job));
        pending.bytes += bytes;
        pending.submitted += 1;
        self.shared.ready.notify_one();
        if pending.submitted < pending.issued {
            self.shared.progress.notify_all();
        }
        // 大记录积压时让提交方等本条落库，避免写线程反复抢占业务连接。超预算的单条独占队列。
        if bytes > MAX_BYTES || (bytes > BATCH_BYTES && pending.submitted - pending.completed > 1) {
            self.wait_for_submitted(pending);
        }
    }

    pub fn flush(&self) -> u64 {
        self.wait_for_submitted(self.shared.pending.lock().unwrap())
    }

    // 只等调用时已提交的写入，持续有新请求也不会饿死查询。
    fn wait_for_submitted(&self, pending: MutexGuard<'_, Pending>) -> u64 {
        if pending.completed == pending.submitted {
            return pending.failed;
        }
        let target = pending.submitted;
        blocking(|| {
            self.shared
                .progress
                .wait_while(pending, |p| p.completed < target)
                .unwrap()
                .failed
        })
    }
}

impl Drop for WriteQueue {
    fn drop(&mut self) {
        self.shared.pending.lock().unwrap().closed = true;
        self.shared.ready.notify_one();
        if self.worker.take().unwrap().join().is_err() {
            crate::trace_error!("log-store", "request log writer stopped unexpectedly");
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/log/queue.rs"]
mod tests;
