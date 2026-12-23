//! channels: Discord gateway channel behind the
//! looplib::channel::Channel trait. Injectable transports;
//! owner gate at the edge; secrets by env name only.
//!
//! Slice status: connect/resume/heartbeat/READY/RESUMED/
//! MESSAGE_CREATE owner-gate skeleton; message-create mapping and the
//! interaction surface are sequenced behind this slice.
pub mod gateway;

use looplib::channel::Channel;
use pluginapi::registry::Disposable;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

#[derive(Debug)]
pub struct DiscordChannel {
    pub token_env: String,
    pub owner_id_env: String,
}

impl Disposable for DiscordChannel {
    fn describe(&self) -> String {
        "discord".to_string()
    }
    fn dispose(self: Box<Self>) -> Result<(), String> {
        Ok(())
    }
}

impl Channel for DiscordChannel {
    fn start(&mut self, stop: Arc<AtomicBool>) -> Result<(), String> {
        crate::gateway::run_gateway(self.token_env.clone(), self.owner_id_env.clone(), stop)
    }
    fn describe(&self) -> String {
        "discord gateway channel".to_string()
    }
}
