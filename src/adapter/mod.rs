pub mod claude;

use anyhow::Result;

use crate::core::model::Event;

pub trait Adapter {
    fn name(&self) -> &'static str;
    fn parse_event(&self, stdin: &str) -> Result<Event>;
}

pub fn by_name(name: &str) -> Option<Box<dyn Adapter>> {
    match name {
        "claude-code" => Some(Box::new(claude::ClaudeAdapter)),
        _ => None,
    }
}
