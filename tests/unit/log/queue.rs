use super::*;
use std::sync::mpsc;
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(3);

#[test]
fn queued_and_in_flight_writes_share_both_limits() {
    for (count, cost) in [(QUEUE_MAX_WRITES, 1), (1, QUEUE_MAX_BYTES)] {
        let db = Db::open(":memory:").unwrap();
        let queue = Arc::new(WriteQueue::new(db.clone()));
        let guard = db.lock();
        let (sent, received) = mpsc::channel();
        let producer = thread::spawn({
            let queue = queue.clone();
            move || {
                for _ in 0..count {
                    queue.submit("a", "test", cost - 1, |_, _| Ok(1));
                }
                sent.send(()).unwrap();
                queue.submit("b", "test", 0, |_, _| Ok(1));
            }
        });
        // 写锁一直被占用，预算内的提交仍应全部返回。
        received.recv_timeout(TIMEOUT).unwrap();
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let pending = queue.shared.pending.lock().unwrap();
            if pending.issued > count {
                assert_eq!(pending.submitted, count);
                assert_eq!(pending.bytes, count as usize * cost);
                assert_eq!(pending.completed, 0);
                break;
            }
            drop(pending);
            assert!(Instant::now() < deadline);
            thread::yield_now();
        }
        drop(guard);
        producer.join().unwrap();
        assert_eq!(queue.flush(), 0);
        let pending = queue.shared.pending.lock().unwrap();
        assert_eq!(pending.completed, count + 1);
        assert_eq!(pending.bytes, 0);
    }
}

#[test]
fn oversized_write_waits_for_completion_and_cannot_be_overtaken() {
    let mut pending = Pending {
        submitted: 1,
        bytes: 1,
        ..Default::default()
    };
    assert!(pending.must_wait(1, QUEUE_MAX_BYTES + 1));
    assert!(pending.must_wait(2, 1));
    pending.completed = 1;
    pending.bytes = 0;
    assert!(!pending.must_wait(1, QUEUE_MAX_BYTES + 1));
    assert!(pending.must_wait(2, 1));

    let queue = WriteQueue::new(Db::open(":memory:").unwrap());
    queue.submit("large", "test", QUEUE_MAX_BYTES, |_, _| Ok(1));
    let pending = queue.shared.pending.lock().unwrap();
    assert_eq!(pending.completed, 1);
    assert_eq!(pending.bytes, 0);
}
