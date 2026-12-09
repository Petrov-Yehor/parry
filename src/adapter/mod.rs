pub mod claude;
pub mod codex;
pub mod cursor;
pub mod gemini;

use anyhow::Result;

use crate::core::model::Event;

/// Turns an agent's hook payload (stdin) into a common `Event`.
pub trait Adapter {
    fn name(&self) -> &'static str;
    fn parse_event(&self, stdin: &str) -> Result<Event>;
    /// What the pre-command hook must print on stdout after every run
    /// (success or not), for agents that require a JSON answer.
    fn pre_hook_stdout(&self) -> Option<&'static str> {
        None
    }
}

pub fn by_name(name: &str) -> Option<Box<dyn Adapter>> {
    match name {
        "claude-code" => Some(Box::new(claude::ClaudeAdapter)),
        "cursor" => Some(Box::new(cursor::CursorAdapter)),
        "gemini" => Some(Box::new(gemini::GeminiAdapter)),
        "codex" => Some(Box::new(codex::CodexAdapter)),
        _ => None,
    }
}
