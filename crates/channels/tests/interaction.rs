use std::sync::atomic::AtomicBool;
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
fn owner_interaction_reaches_callback_stranger_dropped() {
    let received: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let queue: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(vec![
        r#"{"op":0,"t":"INTERACTION_CREATE","s":2,"d":{"id":"i1","type":2,"token":"t1","channel_id":"c1","member":{"user":{"id":"own"}},"data":{"custom_id":"btn"}}}"#.to_string(),
        r#"{"op":0,"t":"INTERACTION_CREATE","s":3,"d":{"id":"i2","type":2,"token":"t2","channel_id":"c1","member":{"user":{"id":"stranger"}},"data":{"custom_id":"btn2"}}}"#.to_string(),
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
        on_message: None,
        on_interaction: Some(cb),
        fetch_channel_type: None,
        open: Some(opener),
    };
    assert!(run_gateway_with(opts, stop.clone()).is_ok());
    std::thread::sleep(std::time::Duration::from_millis(600));
    let snap = received.lock().unwrap().clone();
    let joined = snap.join("\n");
    assert!(joined.contains("\"userId\":\"own\""), "{joined}");
    assert!(!joined.contains("stranger"), "{joined}");
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
}
