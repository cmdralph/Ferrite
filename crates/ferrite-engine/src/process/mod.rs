//! Tabs in their own processes (ARCHITECTURE.md §3b).
//!
//! - `protocol`: the messages between the browser and a renderer
//! - `frames`: display lists, fonts and images across the process boundary
//! - `policy`: what a renderer may ask the browser for
//! - `outbox`: the queue in front of the writer thread of a pipe
//! - `host`: the browser's side: start, talk to, check, watch and end a
//!   renderer ([`spawn_tab_process`], [`ProcessTab`])
//! - `renderer`: the renderer's side ([`run_renderer`])
//! - `watchdog`, `memory`: one thread that pings, measures and reaps
//! - `pipe`, `link`: in-memory pipes, and connections over them, for tests

mod frames;
mod host;
mod link;
mod memory;
mod outbox;
mod pipe;
mod policy;
mod protocol;
mod renderer;
mod watchdog;

pub use host::{
    ProcessConfig, ProcessLimits, ProcessTab, RendererCommand, end_renderers, spawn_tab_process,
};
pub use renderer::{run_renderer, stdio};

pub(crate) use host::{live_threads, unreaped_children};
pub(crate) use link::spawn_over_pipes;
pub(crate) use watchdog::Watchdog;

/// See [`crate::testing::title_event_message`].
pub(crate) fn testing_title_event(title: &str) -> Vec<u8> {
    protocol::title_event(title)
}
