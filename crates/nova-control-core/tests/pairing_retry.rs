use std::{sync::{Arc, Mutex, atomic::{AtomicUsize, Ordering}}, time::Duration};
use nova_control_core::retry_pairing;

struct Active(Arc<AtomicUsize>);
impl Drop for Active {
    fn drop(&mut self) { self.0.fetch_sub(1, Ordering::SeqCst); }
}

#[tokio::test]
async fn failure_and_foreground_restart_the_listener_without_overlap() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let errors = Arc::new(Mutex::new(Vec::new()));
    let active = Arc::new(AtomicUsize::new(0));
    let foreground = Arc::new(tokio::sync::Notify::new());
    let (started_tx, mut started_rx) = tokio::sync::mpsc::unbounded_channel();
    let task = tokio::spawn({
        let attempts = attempts.clone(); let errors = errors.clone(); let foreground = foreground.clone(); let active = active.clone();
        async move {
            retry_pairing(&foreground, || {
                let n = attempts.fetch_add(1, Ordering::SeqCst);
                assert_eq!(active.fetch_add(1, Ordering::SeqCst), 0);
                let guard = Active(active.clone());
                started_tx.send(n).unwrap();
                async move {
                    let _guard = guard;
                    match n {
                        0 => Err("bind failed"),
                        1 => std::future::pending().await,
                        _ => Ok("paired"),
                    }
                }
            }, || {}, |e| errors.lock().unwrap().push(*e)).await
        }
    });
    assert_eq!(started_rx.recv().await, Some(0));
    assert_eq!(started_rx.recv().await, Some(1));
    assert_eq!(*errors.lock().unwrap(), ["bind failed"]);
    foreground.notify_one();
    assert_eq!(started_rx.recv().await, Some(2));
    assert_eq!(tokio::time::timeout(Duration::from_secs(2), task).await.unwrap().unwrap(), "paired");
    assert_eq!(active.load(Ordering::SeqCst), 0);
}
