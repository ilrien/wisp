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
fn gateway_sends_identify_then_heartbeat_on_op10() {
    let sent: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let queue: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(vec![
        r#"{"op":10,"d":{"heartbeat_interval":50},"s":null,"t":null}"#.to_string(),
    ]));
    let sent_c = sent.clone();
    let queue_c = queue.clone();
    let fake = Arc::new(Mutex::new(Fake {
        sent: sent_c.clone(),
        queue: queue_c.clone(),
    }));
    let opener: Arc<dyn Fn(&str) -> Result<Box<dyn Stream>, String> + Send + Sync> =
        Arc::new(move |_url| {
            let f = fake.clone();
            let inner: Box<dyn Stream> = Box::new(Fake {
                sent: sent_c.clone(),
                queue: queue_c.clone(),
            });
            let _ = f;
            Ok(inner)
        });
    let stop = Arc::new(AtomicBool::new(false));
    let opts = GatewayOpts {
        token_env: "DISCORD_TOKEN_TEST".to_string(),
        owner_id_env: "DISCORD_OWNER_TEST".to_string(),
        gateway_url: Some("wss://fake.test".to_string()),
        log: None,
        on_message: None,
        on_interaction: None,
        fetch_channel_type: None,
        open: Some(opener),
    };
    std::env::set_var("DISCORD_TOKEN_TEST", "tok");
    std::env::set_var("DISCORD_OWNER_TEST", "own");
    let r = run_gateway_with(opts, stop.clone());
    assert!(r.is_ok());
    std::thread::sleep(std::time::Duration::from_millis(400));
    let snapshot = sent.lock().unwrap().clone();
    let joined = snapshot.join("\n");
    assert!(joined.contains("\"op\":2"), "{joined}");
    assert!(joined.contains("\"op\":1"), "{joined}");
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
}
