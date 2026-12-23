use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::sync::Mutex;

use channels::gateway::{run_gateway_with, GatewayOpts, Stream};

struct Fake {
    sent: Arc<Mutex<Vec<String>>>,
    queue: Arc<Mutex<Vec<String>>>,
}

impl Stream for Fake {
    fn send_text(&mut self, text: &str) -> Result<(), String> {
        self.sent.lock().unwrap().push(text.to_string());
        Ok(())
    }
    fn read_text(&mut self) -> Result<Option<String>, String> {
        if let Some(line) = self.queue.lock().unwrap().pop() {
            Ok(Some(line))
        } else {
            std::thread::sleep(std::time::Duration::from_millis(100));
            Ok(Some(" ".to_string()))
        }
    }
    fn close(&mut self) {}
}

#[test]
fn channel_type_fetched_once_then_cached() {
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_c = calls.clone();
    let fetcher: Arc<dyn Fn(&str) -> Result<Option<i64>, String> + Send + Sync> =
        Arc::new(move |_id| {
            calls_c.fetch_add(1, Ordering::Relaxed);
            Ok(Some(1))
        });
    let received: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let queue: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(vec![
        r#"{"op":0,"t":"MESSAGE_CREATE","s":1,"d":{"id":"m1","channel_id":"c1","author":{"id":"own","bot":false},"content":"a","channel":{"type":0}}}"#.to_string(),
        r#"{"op":0,"t":"MESSAGE_CREATE","s":2,"d":{"id":"m2","channel_id":"c1","author":{"id":"own","bot":false},"content":"b","channel":{"type":0}}}"#.to_string(),
    ]));
    let recv = received.clone();
    let cb: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(move |line| {
        recv.lock().unwrap().push(line.to_string());
    });
    let sent_c: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let queue_c = queue.clone();
    let opener: Arc<dyn Fn(&str) -> Result<Box<dyn Stream>, String> + Send + Sync> =
        Arc::new(move |_url| {
            let inner: Box<dyn Stream> = Box::new(Fake {
                sent: sent_c.clone(),
                queue: queue_c.clone(),
            });
            Ok(inner)
        });
    std::env::set_var("DISCORD_TOKEN_TEST", "tok");
    std::env::set_var("DISCORD_OWNER_TEST", "own");
    let stop = Arc::new(AtomicBool::new(false));
    let opts = GatewayOpts {
        token_env: "DISCORD_TOKEN_TEST".to_string(),
        owner_id_env: "DISCORD_OWNER_TEST".to_string(),
        gateway_url: Some("wss://fake.test".to_string()),
        log: None,
        on_message: Some(cb),
        on_interaction: None,
        fetch_channel_type: Some(fetcher),
        open: Some(opener),
    };
    assert!(run_gateway_with(opts, stop.clone()).is_ok());
    std::thread::sleep(std::time::Duration::from_millis(600));
    let snap = received.lock().unwrap().clone();
    assert_eq!(snap.len(), 2, "{:?}", snap);
    assert_eq!(
        calls.load(Ordering::Relaxed),
        1,
        "cache: one fetch for two messages"
    );
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
}
