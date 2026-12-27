//! Channel seam conformance (fork carve-out): the trait
//! contract ships with coverage, never bare.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use looplib::channel::{Channel, ChannelReply};
use pluginapi::registry::Disposable;

#[derive(Debug)]
struct DummyChannel {
    started: bool,
}

impl Disposable for DummyChannel {
    fn describe(&self) -> String {
        "dummy".to_string()
    }
    fn dispose(self: Box<Self>) -> Result<(), String> {
        Ok(())
    }
}

impl Channel for DummyChannel {
    fn start(&mut self, stop: Arc<AtomicBool>) -> Result<(), String> {
        self.started = true;
        let _ = stop;
        Ok(())
    }
    fn describe(&self) -> String {
        "dummy channel".to_string()
    }
    fn deliver(&mut self, reply: &ChannelReply) -> Result<(), String> {
        if reply.text.is_empty() {
            return Err("an empty reply is not a send".to_string());
        }
        Ok(())
    }
}

#[test]
fn a_channel_starts_and_describes() {
    let mut c = DummyChannel { started: false };
    let stop = Arc::new(AtomicBool::new(false));
    assert!(c.start(stop).is_ok());
    assert!(c.started);
    assert_eq!(looplib::channel::Channel::describe(&c), "dummy channel");
}

#[test]
fn a_channel_reports_start_failure() {
    struct Broken;
    impl core::fmt::Debug for Broken {
        fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            f.write_str("Broken")
        }
    }
    impl Disposable for Broken {
        fn describe(&self) -> String {
            "broken".to_string()
        }
        fn dispose(self: Box<Self>) -> Result<(), String> {
            Ok(())
        }
    }
    impl Channel for Broken {
        fn start(&mut self, _stop: Arc<AtomicBool>) -> Result<(), String> {
            Err("cannot run".to_string())
        }
        fn describe(&self) -> String {
            "broken channel".to_string()
        }
        fn deliver(&mut self, _reply: &ChannelReply) -> Result<(), String> {
            Err("cannot send".to_string())
        }
    }
    let mut b = Broken;
    assert_eq!(
        b.start(Arc::new(AtomicBool::new(false))),
        Err("cannot run".to_string())
    );
    let _ = Ordering::Relaxed;
}

#[test]
fn a_channel_reports_an_undeliverable_reply() {
    let mut c = DummyChannel { started: false };
    let reply = ChannelReply {
        conversation: "discord:dm:c1".to_string(),
        session_id: "discord-dm-00000000000000000000000000000000".to_string(),
        route: "c1".to_string(),
        text: "hello".to_string(),
    };
    assert!(c.deliver(&reply).is_ok());
    let empty = ChannelReply {
        text: String::new(),
        ..reply
    };
    assert_eq!(
        c.deliver(&empty),
        Err("an empty reply is not a send".to_string())
    );
}
